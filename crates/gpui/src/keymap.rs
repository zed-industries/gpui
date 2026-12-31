mod binding;
mod context;

pub use binding::*;
pub use context::*;

use crate::{Action, AsKeystroke, Keystroke, Unbind, is_no_action, is_unbind};
use gpui_util::collections::TypeIdHashMap;
use smallvec::SmallVec;
use std::cmp::Reverse;

/// An opaque identifier of which version of the keymap is currently active.
/// The keymap's version is changed whenever bindings are added or removed.
#[derive(Copy, Clone, Eq, PartialEq, Default)]
pub struct KeymapVersion(usize);

/// A collection of key bindings for the user's application.
#[derive(Default)]
pub struct Keymap {
    bindings: Vec<KeyBinding>,
    binding_indices_by_action_id: TypeIdHashMap<SmallVec<[usize; 3]>>,
    disabled_binding_indices: Vec<usize>,
    key_sequence_precedence: KeySequencePrecedence,
    version: KeymapVersion,
}

/// Decides whether to wait for more input when the keystrokes so far match one binding and are
/// also the start of a longer one, like `ctrl-k` and `ctrl-k ctrl-s`.
///
/// While GPUI waits, the shorter binding runs if the next key doesn't continue the longer one, or
/// after a timeout. Without waiting, the shorter binding runs immediately and the longer one can't
/// be reached. Set this for an app with [`App::set_key_sequence_precedence`].
///
/// [`App::set_key_sequence_precedence`]: crate::App::set_key_sequence_precedence
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum KeySequencePrecedence {
    /// Wait if the longer binding matches a deeper context than the shorter one, or was added
    /// later. This keeps the most bindings reachable.
    #[default]
    DeeperOrLater,
    /// Wait if the longer binding would win over the shorter one if both had the same keystrokes:
    /// it matches a deeper context, or the same context and was added later.
    DeepestThenLatest,
}

impl KeySequencePrecedence {
    fn waits_for(self, longer: BindingPrecedence, shorter: BindingPrecedence) -> bool {
        match self {
            Self::DeeperOrLater => longer.depth > shorter.depth || longer.index > shorter.index,
            Self::DeepestThenLatest => longer > shorter,
        }
    }
}

/// How a matching binding ranks against others. The greatest one wins.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct BindingPrecedence {
    // Compared first, so keep it above `index`.
    depth: usize,
    index: BindingIndex,
}

/// Index of a binding within a keymap.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct BindingIndex(usize);

fn disabled_binding_matches_context(disabled_binding: &KeyBinding, binding: &KeyBinding) -> bool {
    match (
        &disabled_binding.context_predicate,
        &binding.context_predicate,
    ) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(disabled_predicate), Some(predicate)) => disabled_predicate.is_superset(predicate),
    }
}

/// Smaller is stronger. Bindings without a meta are treated as user bindings.
fn source_rank(binding: &KeyBinding) -> u32 {
    binding.meta.map_or(0, |meta| meta.0)
}

fn binding_is_unbound(disabled_binding: &KeyBinding, binding: &KeyBinding) -> bool {
    disabled_binding.keystrokes == binding.keystrokes
        && disabled_binding
            .action()
            .as_any()
            .downcast_ref::<Unbind>()
            .is_some_and(|unbind| unbind.0.as_ref() == binding.action.name())
}

/// The typed `input` followed by the keystrokes that complete `binding`.
///
/// Uses the typed input rather than the binding's own keystrokes. A typed keystroke can match
/// through its physical key, like `alt-s`, or the character it produced, like `ß`.
fn full_input<'a>(
    input: &'a [impl AsKeystroke],
    binding: &'a KeyBinding,
) -> SmallVec<[&'a Keystroke; 4]> {
    let remaining = &binding.keystrokes[input.len()..];
    input
        .iter()
        .map(AsKeystroke::as_keystroke)
        .chain(remaining.iter().map(AsKeystroke::as_keystroke))
        .collect()
}

impl Keymap {
    /// Create a new keymap with the given bindings.
    pub fn new(bindings: Vec<KeyBinding>) -> Self {
        let mut this = Self::default();
        this.add_bindings(bindings);
        this
    }

    /// Get the current version of the keymap.
    pub fn version(&self) -> KeymapVersion {
        self.version
    }

    /// Add more bindings to the keymap.
    pub fn add_bindings<T: IntoIterator<Item = KeyBinding>>(&mut self, bindings: T) {
        for binding in bindings {
            let action_id = binding.action().as_any().type_id();
            if is_no_action(&*binding.action) || is_unbind(&*binding.action) {
                self.disabled_binding_indices.push(self.bindings.len());
            } else {
                self.binding_indices_by_action_id
                    .entry(action_id)
                    .or_default()
                    .push(self.bindings.len());
            }
            self.bindings.push(binding);
        }

        self.version.0 += 1;
    }

    /// Returns how this keymap decides whether to wait for a longer binding.
    pub fn key_sequence_precedence(&self) -> KeySequencePrecedence {
        self.key_sequence_precedence
    }

    /// Sets how this keymap decides whether to wait for a longer binding.
    pub fn set_key_sequence_precedence(&mut self, precedence: KeySequencePrecedence) {
        self.key_sequence_precedence = precedence;
    }

    /// Remove all bindings. Keeps the [`KeySequencePrecedence`].
    pub fn clear(&mut self) {
        self.bindings.clear();
        self.binding_indices_by_action_id.clear();
        self.disabled_binding_indices.clear();
        self.version.0 += 1;
    }

    /// Iterate over all bindings, in the order they were added.
    pub fn bindings(&self) -> impl DoubleEndedIterator<Item = &KeyBinding> + ExactSizeIterator {
        self.bindings.iter()
    }

    /// Iterate over all bindings for the given action, in the order they were added. For display,
    /// the last binding should take precedence.
    pub fn bindings_for_action<'a>(
        &'a self,
        action: &'a dyn Action,
    ) -> impl 'a + DoubleEndedIterator<Item = &'a KeyBinding> {
        let action_id = action.type_id();
        let binding_indices = self
            .binding_indices_by_action_id
            .get(&action_id)
            .map_or(&[] as _, SmallVec::as_slice)
            .iter();

        binding_indices.filter_map(|ix| {
            let binding = &self.bindings[*ix];
            if !binding.action().partial_eq(action) {
                return None;
            }

            for disabled_ix in &self.disabled_binding_indices {
                if disabled_ix > ix {
                    let disabled_binding = &self.bindings[*disabled_ix];
                    if disabled_binding.keystrokes != binding.keystrokes {
                        continue;
                    }

                    if is_no_action(&*disabled_binding.action) {
                        if source_rank(binding) >= source_rank(disabled_binding)
                            && disabled_binding_matches_context(disabled_binding, binding)
                        {
                            return None;
                        }
                    } else if is_unbind(&*disabled_binding.action)
                        && disabled_binding_matches_context(disabled_binding, binding)
                        && binding_is_unbound(disabled_binding, binding)
                    {
                        return None;
                    }
                }
            }

            Some(binding)
        })
    }

    /// Returns bindings that dispatch this action in the given context, in registration order.
    ///
    /// Leaves out multi-key bindings that can't be reached because a shorter binding runs first.
    /// Also leaves out bindings shadowed by one with higher precedence, although those run if
    /// nothing handles the higher-precedence action. [`Window::bindings_for_action`] includes them.
    ///
    /// [`Window::bindings_for_action`]: crate::Window::bindings_for_action
    pub fn bindings_for_action_in_context<'a>(
        &'a self,
        action: &'a dyn Action,
        context: &'a [KeyContext],
    ) -> impl DoubleEndedIterator<Item = &'a KeyBinding> {
        self.bindings_for_available_action(action, context, |_| true)
    }

    /// Like [`Self::bindings_for_action_in_context`], but also includes a shadowed binding if
    /// `is_available` returns false for the actions of all bindings that shadow it.
    pub(crate) fn bindings_for_available_action<'a>(
        &'a self,
        action: &'a dyn Action,
        context: &'a [KeyContext],
        is_available: impl Fn(&dyn Action) -> bool + 'a,
    ) -> impl DoubleEndedIterator<Item = &'a KeyBinding> {
        self.bindings_for_action(action).filter(move |binding| {
            if !self.is_key_sequence_reachable(binding.keystrokes(), 0, context) {
                return false;
            }

            let candidates = self.resolve_bindings_for_input(
                binding.keystrokes(),
                context,
                self.bindings().enumerate(),
            );
            let first = candidates.first();
            let first_available = candidates
                .iter()
                .find(|(_, candidate)| is_available(candidate.action()));
            [first, first_available]
                .into_iter()
                .flatten()
                .any(|(_, candidate)| candidate.action().partial_eq(action))
        })
    }

    /// Returns all bindings that might match the input without checking context. The bindings
    /// returned in precedence order (reverse of the order they were added to the keymap).
    pub fn all_bindings_for_input(&self, input: &[Keystroke]) -> Vec<KeyBinding> {
        self.bindings()
            .rev()
            .filter(|binding| {
                binding
                    .match_keystrokes(input)
                    .is_some_and(|pending| !pending)
            })
            .cloned()
            .collect()
    }

    /// Returns a list of bindings that match the given input, and a boolean indicating whether to
    /// wait for more input, because a longer binding could match and [`KeySequencePrecedence`]
    /// doesn't let the first returned binding preempt it. Bindings are returned in precedence
    /// order (higher precedence first, reverse of the order they were added to the keymap).
    ///
    /// Precedence is defined by the depth in the tree (matches on the Editor take precedence over
    /// matches on the Pane, then the Workspace, etc.). Bindings with no context are treated as the
    /// same as the deepest context.
    ///
    /// In the case of multiple bindings at the same depth, the ones added to the keymap later take
    /// precedence. User bindings are added after built-in bindings so that they take precedence.
    ///
    /// If a binding has been disabled with `"x": null` it will not be returned. Disabled bindings
    /// are evaluated with the same precedence rules so you can disable a rule in a given context
    /// only. A disabled binding only suppresses bindings from sources with equal or weaker
    /// precedence: a base keymap null hides default bindings, but user bindings still apply.
    pub fn bindings_for_input(
        &self,
        input: &[impl AsKeystroke],
        context_stack: &[KeyContext],
    ) -> (SmallVec<[KeyBinding; 1]>, bool) {
        let (bindings, pending) = self.match_input(input, context_stack);
        (
            bindings
                .into_iter()
                .map(|(_, binding)| binding.clone())
                .collect(),
            pending,
        )
    }

    /// Same as [`Self::bindings_for_input`], but borrows the bindings and includes their precedence.
    fn match_input(
        &self,
        input: &[impl AsKeystroke],
        context_stack: &[KeyContext],
    ) -> (SmallVec<[(BindingPrecedence, &KeyBinding); 1]>, bool) {
        let mut bindings_matching_input = SmallVec::<[(usize, &KeyBinding); 4]>::new();
        let mut bindings_extending_input = Vec::new();
        for (ix, binding) in self.bindings().enumerate() {
            match binding.match_keystrokes(input) {
                Some(true) => bindings_extending_input.push((ix, binding)),
                Some(false) => bindings_matching_input.push((ix, binding)),
                None => {}
            }
        }

        let bindings =
            self.resolve_bindings_for_input(input, context_stack, bindings_matching_input);
        let winner = bindings.first().map(|&(precedence, _)| precedence);
        let pending = self
            .enabled_bindings(&bindings_extending_input, context_stack)
            .any(|(longer, binding)| {
                winner.is_none_or(|shorter| self.key_sequence_precedence.waits_for(longer, shorter))
                    && self.dispatches_after_input(
                        (longer, binding),
                        input,
                        context_stack,
                        &bindings_extending_input,
                    )
            });

        (bindings, pending)
    }

    /// Whether typing `keystrokes` gets to the last one, given that the first `typed` keystrokes
    /// are already pending. It doesn't if a shorter binding runs first.
    fn is_key_sequence_reachable(
        &self,
        keystrokes: &[impl AsKeystroke],
        typed: usize,
        context_stack: &[KeyContext],
    ) -> bool {
        (typed + 1..keystrokes.len()).all(|len| {
            let (_, pending) = self.match_input(&keystrokes[..len], context_stack);
            pending
        })
    }

    /// Finds the bindings for exactly `input` that dispatch would run, highest precedence first.
    /// Leaves out bindings disabled with `null` or `Unbind`.
    ///
    /// `keymap_bindings` must include every binding that could match `input`. For example, leaving
    /// out a `null` binding would make the binding it disables look like it wins. Passing the whole
    /// keymap always meets this. Passing a pre-filtered list is cheaper when resolving many inputs
    /// against it.
    fn resolve_bindings_for_input<'a>(
        &self,
        input: &[impl AsKeystroke],
        context_stack: &[KeyContext],
        keymap_bindings: impl IntoIterator<Item = (usize, &'a KeyBinding)>,
    ) -> SmallVec<[(BindingPrecedence, &'a KeyBinding); 1]> {
        let mut matched_bindings = keymap_bindings
            .into_iter()
            .filter(|(_, binding)| {
                binding
                    .match_keystrokes(input)
                    .is_some_and(|pending| !pending)
            })
            .filter_map(|(ix, binding)| {
                let precedence = self.binding_precedence(ix, binding, context_stack)?;
                Some((precedence, binding))
            })
            .collect::<SmallVec<[_; 1]>>();
        matched_bindings.sort_by_key(|&(precedence, _)| Reverse(precedence));

        let mut unbound_bindings: Vec<&KeyBinding> = Vec::new();
        // A `NoAction` binding suppresses out-ranked bindings from sources with
        // equal or weaker precedence, while bindings from stronger sources (a
        // smaller meta, e.g. a user binding vs a base keymap null) still apply.
        // Bindings without a meta are treated as user bindings.
        let mut no_action_meta: Option<u32> = None;

        matched_bindings.retain(|(_, binding)| {
            let binding = *binding;
            let meta = source_rank(binding);
            if is_no_action(&*binding.action) {
                no_action_meta = Some(no_action_meta.map_or(meta, |existing| existing.min(meta)));
                return false;
            }

            if no_action_meta.is_some_and(|no_action_meta| meta >= no_action_meta) {
                return false;
            }

            if is_unbind(&*binding.action) {
                unbound_bindings.push(binding);
                return false;
            }

            !unbound_bindings
                .iter()
                .any(|disabled_binding| binding_is_unbound(disabled_binding, binding))
        });
        matched_bindings
    }

    /// The bindings in `bindings` that have an action and match the context stack.
    fn enabled_bindings<'a>(
        &self,
        bindings: &[(usize, &'a KeyBinding)],
        context_stack: &[KeyContext],
    ) -> impl Iterator<Item = (BindingPrecedence, &'a KeyBinding)> {
        bindings
            .iter()
            .filter(|(_, binding)| !is_no_action(&*binding.action) && !is_unbind(&*binding.action))
            .filter_map(|&(ix, binding)| {
                let precedence = self.binding_precedence(ix, binding, context_stack)?;
                Some((precedence, binding))
            })
    }

    /// Whether typing the rest of `binding` after `input` would dispatch it, so that it isn't
    /// disabled with `null` or `Unbind`. `bindings_extending_input` must include every binding that
    /// starts with `input` and is longer.
    fn dispatches_after_input(
        &self,
        (precedence, binding): (BindingPrecedence, &KeyBinding),
        input: &[impl AsKeystroke],
        context_stack: &[KeyContext],
        bindings_extending_input: &[(usize, &KeyBinding)],
    ) -> bool {
        self.resolve_bindings_for_input(
            &full_input(input, binding),
            context_stack,
            bindings_extending_input.iter().copied(),
        )
        .iter()
        .any(|(dispatched, _)| dispatched.index == precedence.index)
    }

    /// Check if the given binding is enabled, given a certain key context.
    /// Returns the deepest depth at which the binding matches, or None if it doesn't match.
    fn binding_enabled(&self, binding: &KeyBinding, contexts: &[KeyContext]) -> Option<usize> {
        if let Some(predicate) = &binding.context_predicate {
            predicate.depth_of(contexts)
        } else {
            Some(contexts.len())
        }
    }

    fn binding_precedence(
        &self,
        ix: usize,
        binding: &KeyBinding,
        contexts: &[KeyContext],
    ) -> Option<BindingPrecedence> {
        Some(BindingPrecedence {
            depth: self.binding_enabled(binding, contexts)?,
            index: BindingIndex(ix),
        })
    }

    /// Find the bindings that can follow the current input sequence, in precedence order. Only
    /// includes bindings that dispatch would run for their full keystrokes, so bindings disabled
    /// with `null` or `Unbind` are left out. So are bindings that can't be reached because a shorter
    /// binding runs first.
    pub fn possible_next_bindings_for_input(
        &self,
        input: &[Keystroke],
        context_stack: &[KeyContext],
    ) -> Vec<KeyBinding> {
        let (_, pending) = self.match_input(input, context_stack);
        if !pending {
            return Vec::new();
        }

        // Keeps `null` and `Unbind` bindings, which can disable candidates.
        let bindings_extending_input = self
            .bindings()
            .enumerate()
            .filter(|(_, binding)| {
                binding
                    .match_keystrokes(input)
                    .is_some_and(|pending| pending)
            })
            .collect::<Vec<_>>();

        let mut candidates = self
            .enabled_bindings(&bindings_extending_input, context_stack)
            .filter(|&(precedence, binding)| {
                self.dispatches_after_input(
                    (precedence, binding),
                    input,
                    context_stack,
                    &bindings_extending_input,
                ) && self.is_key_sequence_reachable(
                    &full_input(input, binding),
                    input.len(),
                    context_stack,
                )
            })
            .collect::<Vec<_>>();
        candidates.sort_unstable_by_key(|&(precedence, _)| Reverse(precedence));

        candidates
            .into_iter()
            .map(|(_, binding)| binding.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate as gpui;
    use gpui::{NoAction, Unbind};

    actions!(
        test_only,
        [ActionAlpha, ActionBeta, ActionGamma, ActionDelta,]
    );

    #[test]
    fn test_keymap() {
        let bindings = [
            KeyBinding::new("ctrl-a", ActionAlpha {}, None),
            KeyBinding::new("ctrl-a", ActionBeta {}, Some("pane")),
            KeyBinding::new("ctrl-a", ActionGamma {}, Some("editor && mode==full")),
        ];

        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings.clone());

        // global bindings are enabled in all contexts
        assert_eq!(keymap.binding_enabled(&bindings[0], &[]), Some(0));
        assert_eq!(
            keymap.binding_enabled(&bindings[0], &[KeyContext::parse("terminal").unwrap()]),
            Some(1)
        );

        // contextual bindings are enabled in contexts that match their predicate
        assert_eq!(
            keymap.binding_enabled(&bindings[1], &[KeyContext::parse("barf x=y").unwrap()]),
            None
        );
        assert_eq!(
            keymap.binding_enabled(&bindings[1], &[KeyContext::parse("pane x=y").unwrap()]),
            Some(1)
        );

        assert_eq!(
            keymap.binding_enabled(&bindings[2], &[KeyContext::parse("editor").unwrap()]),
            None
        );
        assert_eq!(
            keymap.binding_enabled(
                &bindings[2],
                &[KeyContext::parse("editor mode=full").unwrap()]
            ),
            Some(1)
        );
    }

    #[test]
    fn test_depth_precedence() {
        let bindings = [
            KeyBinding::new("ctrl-a", ActionBeta {}, Some("pane")),
            KeyBinding::new("ctrl-a", ActionGamma {}, Some("editor")),
        ];

        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        let (result, pending) = keymap.bindings_for_input(
            &[Keystroke::parse("ctrl-a").unwrap()],
            &[
                KeyContext::parse("pane").unwrap(),
                KeyContext::parse("editor").unwrap(),
            ],
        );

        assert!(!pending);
        assert_eq!(result.len(), 2);
        assert!(result[0].action.partial_eq(&ActionGamma {}));
        assert!(result[1].action.partial_eq(&ActionBeta {}));
    }

    #[test]
    fn test_keymap_disabled() {
        let bindings = [
            KeyBinding::new("ctrl-a", ActionAlpha {}, Some("editor")),
            KeyBinding::new("ctrl-b", ActionAlpha {}, Some("editor")),
            KeyBinding::new("ctrl-a", NoAction {}, Some("editor && mode==full")),
            KeyBinding::new("ctrl-b", NoAction {}, None),
        ];

        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        // binding is only enabled in a specific context
        assert!(
            keymap
                .bindings_for_input(
                    &[Keystroke::parse("ctrl-a").unwrap()],
                    &[KeyContext::parse("barf").unwrap()],
                )
                .0
                .is_empty()
        );
        assert!(
            !keymap
                .bindings_for_input(
                    &[Keystroke::parse("ctrl-a").unwrap()],
                    &[KeyContext::parse("editor").unwrap()],
                )
                .0
                .is_empty()
        );

        // binding is disabled in a more specific context
        assert!(
            keymap
                .bindings_for_input(
                    &[Keystroke::parse("ctrl-a").unwrap()],
                    &[KeyContext::parse("editor mode=full").unwrap()],
                )
                .0
                .is_empty()
        );

        // binding is globally disabled
        assert!(
            keymap
                .bindings_for_input(
                    &[Keystroke::parse("ctrl-b").unwrap()],
                    &[KeyContext::parse("barf").unwrap()],
                )
                .0
                .is_empty()
        );
    }

    #[test]
    /// Tests for https://github.com/zed-industries/zed/issues/30259
    fn test_multiple_keystroke_binding_disabled() {
        let bindings = [
            KeyBinding::new("space w w", ActionAlpha {}, Some("workspace")),
            KeyBinding::new("space w w", NoAction {}, Some("editor")),
        ];

        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        let space = || Keystroke::parse("space").unwrap();
        let w = || Keystroke::parse("w").unwrap();

        let space_w = [space(), w()];
        let space_w_w = [space(), w(), w()];

        let workspace_context = || [KeyContext::parse("workspace").unwrap()];

        let editor_workspace_context = || {
            [
                KeyContext::parse("workspace").unwrap(),
                KeyContext::parse("editor").unwrap(),
            ]
        };

        // Ensure `space` results in pending input on the workspace, but not editor
        let space_workspace = keymap.bindings_for_input(&[space()], &workspace_context());
        assert!(space_workspace.0.is_empty());
        assert!(space_workspace.1);

        let space_editor = keymap.bindings_for_input(&[space()], &editor_workspace_context());
        assert!(space_editor.0.is_empty());
        assert!(!space_editor.1);

        // Ensure `space w` results in pending input on the workspace, but not editor
        let space_w_workspace = keymap.bindings_for_input(&space_w, &workspace_context());
        assert!(space_w_workspace.0.is_empty());
        assert!(space_w_workspace.1);

        let space_w_editor = keymap.bindings_for_input(&space_w, &editor_workspace_context());
        assert!(space_w_editor.0.is_empty());
        assert!(!space_w_editor.1);

        // Ensure `space w w` results in the binding in the workspace, but not in the editor
        let space_w_w_workspace = keymap.bindings_for_input(&space_w_w, &workspace_context());
        assert!(!space_w_w_workspace.0.is_empty());
        assert!(!space_w_w_workspace.1);

        let space_w_w_editor = keymap.bindings_for_input(&space_w_w, &editor_workspace_context());
        assert!(space_w_w_editor.0.is_empty());
        assert!(!space_w_w_editor.1);

        // Now test what happens if we have another binding defined AFTER the NoAction
        // that should result in pending
        let bindings = [
            KeyBinding::new("space w w", ActionAlpha {}, Some("workspace")),
            KeyBinding::new("space w w", NoAction {}, Some("editor")),
            KeyBinding::new("space w x", ActionAlpha {}, Some("editor")),
        ];
        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        let space_editor = keymap.bindings_for_input(&[space()], &editor_workspace_context());
        assert!(space_editor.0.is_empty());
        assert!(space_editor.1);

        // Now test what happens if we have another binding defined BEFORE the NoAction
        // that should result in pending
        let bindings = [
            KeyBinding::new("space w w", ActionAlpha {}, Some("workspace")),
            KeyBinding::new("space w x", ActionAlpha {}, Some("editor")),
            KeyBinding::new("space w w", NoAction {}, Some("editor")),
        ];
        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        let space_editor = keymap.bindings_for_input(&[space()], &editor_workspace_context());
        assert!(space_editor.0.is_empty());
        assert!(space_editor.1);

        // Now test what happens if we have another binding defined at a higher context
        // that should result in pending
        let bindings = [
            KeyBinding::new("space w w", ActionAlpha {}, Some("workspace")),
            KeyBinding::new("space w x", ActionAlpha {}, Some("workspace")),
            KeyBinding::new("space w w", NoAction {}, Some("editor")),
        ];
        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        let space_editor = keymap.bindings_for_input(&[space()], &editor_workspace_context());
        assert!(space_editor.0.is_empty());
        assert!(space_editor.1);
    }

    #[test]
    fn test_override_multikey() {
        let bindings = [
            KeyBinding::new("ctrl-w left", ActionAlpha {}, Some("editor")),
            KeyBinding::new("ctrl-w", NoAction {}, Some("editor")),
        ];

        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        // Ensure `space` results in pending input on the workspace, but not editor
        let (result, pending) = keymap.bindings_for_input(
            &[Keystroke::parse("ctrl-w").unwrap()],
            &[KeyContext::parse("editor").unwrap()],
        );
        assert!(result.is_empty());
        assert!(pending);

        let bindings = [
            KeyBinding::new("ctrl-w left", ActionAlpha {}, Some("editor")),
            KeyBinding::new("ctrl-w", ActionBeta {}, Some("editor")),
        ];

        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        // Ensure `space` results in pending input on the workspace, but not editor
        let (result, pending) = keymap.bindings_for_input(
            &[Keystroke::parse("ctrl-w").unwrap()],
            &[KeyContext::parse("editor").unwrap()],
        );
        assert_eq!(result.len(), 1);
        assert!(!pending);
    }

    #[test]
    fn test_simple_disable() {
        let bindings = [
            KeyBinding::new("ctrl-x", ActionAlpha {}, Some("editor")),
            KeyBinding::new("ctrl-x", NoAction {}, Some("editor")),
        ];

        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        // Ensure `space` results in pending input on the workspace, but not editor
        let (result, pending) = keymap.bindings_for_input(
            &[Keystroke::parse("ctrl-x").unwrap()],
            &[KeyContext::parse("editor").unwrap()],
        );
        assert!(result.is_empty());
        assert!(!pending);
    }

    #[test]
    fn test_disable_weaker_sources_only() {
        const USER: KeyBindingMetaIndex = KeyBindingMetaIndex(0);
        const VIM: KeyBindingMetaIndex = KeyBindingMetaIndex(1);
        const BASE: KeyBindingMetaIndex = KeyBindingMetaIndex(2);
        const DEFAULT: KeyBindingMetaIndex = KeyBindingMetaIndex(3);

        let editor_context = || [KeyContext::parse("editor").unwrap()];
        let ctrl_x = || [Keystroke::parse("ctrl-x").unwrap()];

        // A base keymap null disables a default binding in the same context.
        let mut keymap = Keymap::default();
        keymap.add_bindings([
            KeyBinding::new("ctrl-x", ActionAlpha {}, Some("editor")).with_meta(DEFAULT),
            KeyBinding::new("ctrl-x", NoAction {}, Some("editor")).with_meta(BASE),
        ]);
        let (result, _) = keymap.bindings_for_input(&ctrl_x(), &editor_context());
        assert!(result.is_empty());

        // A user binding is not affected by base keymap or default nulls.
        let mut keymap = Keymap::default();
        keymap.add_bindings([
            KeyBinding::new("ctrl-x", NoAction {}, Some("editor")).with_meta(DEFAULT),
            KeyBinding::new("ctrl-x", NoAction {}, Some("editor")).with_meta(BASE),
            KeyBinding::new("ctrl-x", ActionBeta {}, None).with_meta(USER),
        ]);
        let (result, _) = keymap.bindings_for_input(&ctrl_x(), &editor_context());
        assert_eq!(result.len(), 1);
        assert!(result[0].action.partial_eq(&ActionBeta {}));

        // A user binding at a shallower context is not disabled by a deeper
        // base keymap null.
        let mut keymap = Keymap::default();
        keymap.add_bindings([
            KeyBinding::new("ctrl-x", NoAction {}, Some("editor")).with_meta(BASE),
            KeyBinding::new("ctrl-x", ActionBeta {}, Some("workspace")).with_meta(USER),
        ]);
        let (result, _) = keymap.bindings_for_input(
            &ctrl_x(),
            &[
                KeyContext::parse("workspace").unwrap(),
                KeyContext::parse("editor").unwrap(),
            ],
        );
        assert_eq!(result.len(), 1);
        assert!(result[0].action.partial_eq(&ActionBeta {}));

        // A vim binding survives a base keymap null, and a user null disables
        // everything.
        let mut keymap = Keymap::default();
        keymap.add_bindings([
            KeyBinding::new("ctrl-x", ActionAlpha {}, Some("editor")).with_meta(DEFAULT),
            KeyBinding::new("ctrl-x", NoAction {}, Some("editor")).with_meta(BASE),
            KeyBinding::new("ctrl-x", ActionGamma {}, Some("editor")).with_meta(VIM),
        ]);
        let (result, _) = keymap.bindings_for_input(&ctrl_x(), &editor_context());
        assert_eq!(result.len(), 1);
        assert!(result[0].action.partial_eq(&ActionGamma {}));

        let mut keymap = Keymap::default();
        keymap.add_bindings([
            KeyBinding::new("ctrl-x", ActionAlpha {}, Some("editor")).with_meta(DEFAULT),
            KeyBinding::new("ctrl-x", ActionGamma {}, Some("editor")).with_meta(VIM),
            KeyBinding::new("ctrl-x", NoAction {}, Some("editor")).with_meta(USER),
        ]);
        let (result, _) = keymap.bindings_for_input(&ctrl_x(), &editor_context());
        assert!(result.is_empty());
    }

    #[test]
    fn test_fail_to_disable() {
        // disabled at the wrong level
        let bindings = [
            KeyBinding::new("ctrl-x", ActionAlpha {}, Some("editor")),
            KeyBinding::new("ctrl-x", NoAction {}, Some("workspace")),
        ];

        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        // Ensure `space` results in pending input on the workspace, but not editor
        let (result, pending) = keymap.bindings_for_input(
            &[Keystroke::parse("ctrl-x").unwrap()],
            &[
                KeyContext::parse("workspace").unwrap(),
                KeyContext::parse("editor").unwrap(),
            ],
        );
        assert_eq!(result.len(), 1);
        assert!(!pending);
    }

    #[test]
    fn test_disable_deeper() {
        let bindings = [
            KeyBinding::new("ctrl-x", ActionAlpha {}, Some("workspace")),
            KeyBinding::new("ctrl-x", NoAction {}, Some("editor")),
        ];

        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        // Ensure `space` results in pending input on the workspace, but not editor
        let (result, pending) = keymap.bindings_for_input(
            &[Keystroke::parse("ctrl-x").unwrap()],
            &[
                KeyContext::parse("workspace").unwrap(),
                KeyContext::parse("editor").unwrap(),
            ],
        );
        assert_eq!(result.len(), 0);
        assert!(!pending);
    }

    #[test]
    fn test_pending_match_enabled() {
        let bindings = [
            KeyBinding::new("ctrl-x", ActionBeta, Some("vim_mode == normal")),
            KeyBinding::new("ctrl-x 0", ActionAlpha, Some("Workspace")),
        ];
        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        let matched = keymap.bindings_for_input(
            &[Keystroke::parse("ctrl-x")].map(Result::unwrap),
            &[
                KeyContext::parse("Workspace"),
                KeyContext::parse("Pane"),
                KeyContext::parse("Editor vim_mode=normal"),
            ]
            .map(Result::unwrap),
        );
        assert_eq!(matched.0.len(), 1);
        assert!(matched.0[0].action.partial_eq(&ActionBeta));
        assert!(matched.1);
    }

    #[test]
    fn test_pending_match_enabled_extended() {
        let bindings = [
            KeyBinding::new("ctrl-x", ActionBeta, Some("vim_mode == normal")),
            KeyBinding::new("ctrl-x 0", NoAction, Some("Workspace")),
        ];
        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        let matched = keymap.bindings_for_input(
            &[Keystroke::parse("ctrl-x")].map(Result::unwrap),
            &[
                KeyContext::parse("Workspace"),
                KeyContext::parse("Pane"),
                KeyContext::parse("Editor vim_mode=normal"),
            ]
            .map(Result::unwrap),
        );
        assert_eq!(matched.0.len(), 1);
        assert!(matched.0[0].action.partial_eq(&ActionBeta));
        assert!(!matched.1);
        let bindings = [
            KeyBinding::new("ctrl-x", ActionBeta, Some("Workspace")),
            KeyBinding::new("ctrl-x 0", NoAction, Some("vim_mode == normal")),
        ];
        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        let matched = keymap.bindings_for_input(
            &[Keystroke::parse("ctrl-x")].map(Result::unwrap),
            &[
                KeyContext::parse("Workspace"),
                KeyContext::parse("Pane"),
                KeyContext::parse("Editor vim_mode=normal"),
            ]
            .map(Result::unwrap),
        );
        assert_eq!(matched.0.len(), 1);
        assert!(matched.0[0].action.partial_eq(&ActionBeta));
        assert!(!matched.1);
    }

    #[test]
    fn test_overriding_prefix() {
        let bindings = [
            KeyBinding::new("ctrl-x 0", ActionAlpha, Some("Workspace")),
            KeyBinding::new("ctrl-x", ActionBeta, Some("vim_mode == normal")),
        ];
        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        let matched = keymap.bindings_for_input(
            &[Keystroke::parse("ctrl-x")].map(Result::unwrap),
            &[
                KeyContext::parse("Workspace"),
                KeyContext::parse("Pane"),
                KeyContext::parse("Editor vim_mode=normal"),
            ]
            .map(Result::unwrap),
        );
        assert_eq!(matched.0.len(), 1);
        assert!(matched.0[0].action.partial_eq(&ActionBeta));
        assert!(!matched.1);
    }

    #[track_caller]
    fn assert_waits_for_longer_binding(keymap: &Keymap, expected: bool) {
        let context_stack = ["Workspace", "Editor"].map(|name| KeyContext::parse(name).unwrap());
        let (_, pending) =
            keymap.bindings_for_input(&[Keystroke::parse("ctrl-k").unwrap()], &context_stack);
        assert_eq!(pending, expected);
    }

    #[test]
    fn test_longer_binding_stays_reachable_when_deeper_or_later() {
        #[track_caller]
        fn assert_waits(bindings: [KeyBinding; 2], expected: bool) {
            assert_waits_for_longer_binding(&Keymap::new(bindings.into()), expected);
        }
        let short = |context| KeyBinding::new("ctrl-k", ActionAlpha, Some(context));
        let long = |context| KeyBinding::new("ctrl-k x", ActionBeta, Some(context));

        assert_waits([long("Editor"), short("Workspace")], true);
        assert_waits([short("Editor"), long("Workspace")], true);
        assert_waits([short("Editor"), long("Editor")], true);

        assert_waits([long("Editor"), short("Editor")], false);
        assert_waits([long("Workspace"), short("Editor")], false);
    }

    #[test]
    fn test_deepest_then_latest_key_sequence_precedence() {
        #[track_caller]
        fn assert_waits(bindings: [KeyBinding; 2], expected: bool) {
            let mut keymap = Keymap::default();
            keymap.set_key_sequence_precedence(KeySequencePrecedence::DeepestThenLatest);
            // Reloading a keymap clears it, which has to keep the setting.
            keymap.clear();
            keymap.add_bindings(bindings);
            assert_waits_for_longer_binding(&keymap, expected);
        }
        let short = |context| KeyBinding::new("ctrl-k", ActionAlpha, Some(context));
        let long = |context| KeyBinding::new("ctrl-k x", ActionBeta, Some(context));

        assert_waits([long("Editor"), short("Workspace")], true);
        assert_waits([short("Editor"), long("Editor")], true);

        assert_waits([short("Editor"), long("Workspace")], false);
        assert_waits([long("Editor"), short("Editor")], false);
        assert_waits([long("Workspace"), short("Editor")], false);
    }

    #[test]
    fn test_only_waits_for_longer_bindings_that_can_dispatch() {
        #[track_caller]
        fn assert_waits(context: &str, disabled_by: KeyBinding, expected: bool) {
            let binding = KeyBinding::new("ctrl-k x", ActionAlpha, Some(context));
            assert_waits_for_longer_binding(&Keymap::new(vec![binding, disabled_by]), expected);
        }
        let null = |context| KeyBinding::new("ctrl-k x", NoAction, Some(context));
        let unbind = |action: &'static str| {
            KeyBinding::new("ctrl-k x", Unbind(action.into()), Some("Editor"))
        };

        assert_waits("Editor", null("Editor"), false);
        assert_waits("Editor", null("Workspace"), true);
        assert_waits("Editor", unbind("test_only::ActionAlpha"), false);
        assert_waits("Editor", unbind("test_only::ActionBeta"), true);

        // Precedence decides what a null disables, not the order alone.
        let keymap = Keymap::new(vec![
            null("Editor"),
            KeyBinding::new("ctrl-k x", ActionAlpha, Some("Workspace")),
        ]);
        assert_waits_for_longer_binding(&keymap, false);
    }

    #[test]
    fn test_bindings_for_action_exclude_unreachable_key_sequences() {
        #[track_caller]
        fn assert_shown(keymap: &Keymap, expected: bool) {
            let context_stack =
                ["Workspace", "Editor"].map(|name| KeyContext::parse(name).unwrap());
            let shown = keymap
                .bindings_for_action_in_context(&ActionBeta, &context_stack)
                .next()
                .is_some();
            assert_eq!(shown, expected);
        }
        let binding = |keystrokes, context| KeyBinding::new(keystrokes, ActionAlpha, Some(context));
        let sequence = |context| KeyBinding::new("ctrl-k x y", ActionBeta, Some(context));

        for prefix in ["ctrl-k", "ctrl-k x"] {
            let preempted = Keymap::new(vec![sequence("Editor"), binding(prefix, "Editor")]);
            assert_shown(&preempted, false);

            let deeper = Keymap::new(vec![sequence("Editor"), binding(prefix, "Workspace")]);
            assert_shown(&deeper, true);

            let null = KeyBinding::new(prefix, NoAction, Some("Editor"));
            let disabled_prefix =
                Keymap::new(vec![sequence("Editor"), binding(prefix, "Editor"), null]);
            assert_shown(&disabled_prefix, true);

            let mut later = Keymap::new(vec![binding(prefix, "Editor"), sequence("Workspace")]);
            assert_shown(&later, true);
            later.set_key_sequence_precedence(KeySequencePrecedence::DeepestThenLatest);
            assert_shown(&later, false);
        }
    }

    #[test]
    fn test_possible_next_bindings_exclude_unreachable_key_sequences() {
        let keymap = Keymap::new(vec![
            KeyBinding::new("ctrl-k x y", ActionAlpha, Some("Editor")),
            KeyBinding::new("ctrl-k x", ActionBeta, Some("Editor")),
            KeyBinding::new("ctrl-j x", ActionAlpha, Some("Editor")),
            KeyBinding::new("ctrl-j", ActionBeta, Some("Editor")),
        ]);
        let possible_next = |input: &'static str| {
            describe_bindings(&keymap.possible_next_bindings_for_input(
                &[Keystroke::parse(input).unwrap()],
                &[KeyContext::parse("Editor").unwrap()],
            ))
        };

        assert_eq!(
            possible_next("ctrl-k"),
            [("ctrl-k x".to_string(), "test_only::ActionBeta")]
        );
        assert_eq!(possible_next("ctrl-j"), []);
    }

    #[test]
    fn test_context_precedence_with_same_source() {
        // Test case: User has both Workspace and Editor bindings for the same key
        // Editor binding should take precedence over Workspace binding
        let bindings = [
            KeyBinding::new("cmd-r", ActionAlpha {}, Some("Workspace")),
            KeyBinding::new("cmd-r", ActionBeta {}, Some("Editor")),
        ];

        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        // Test with context stack: [Workspace, Editor] (Editor is deeper)
        let (result, _) = keymap.bindings_for_input(
            &[Keystroke::parse("cmd-r").unwrap()],
            &[
                KeyContext::parse("Workspace").unwrap(),
                KeyContext::parse("Editor").unwrap(),
            ],
        );

        // Both bindings should be returned, but Editor binding should be first (highest precedence)
        assert_eq!(result.len(), 2);
        assert!(result[0].action.partial_eq(&ActionBeta {})); // Editor binding first
        assert!(result[1].action.partial_eq(&ActionAlpha {})); // Workspace binding second
    }

    #[test]
    fn test_negated_child_context_excludes_only_contexts_below_its_parent() {
        #[track_caller]
        fn assert_enabled(context_stack: &str, enabled: bool) {
            let keymap = Keymap::new(vec![KeyBinding::new(
                "ctrl-a",
                ActionAlpha,
                Some("Pane > !Modal"),
            )]);
            let context_stack = context_stack
                .split(" > ")
                .map(|context| KeyContext::parse(context).unwrap())
                .collect::<Vec<_>>();
            let (bindings, _) =
                keymap.bindings_for_input(&[Keystroke::parse("ctrl-a").unwrap()], &context_stack);
            assert_eq!(!bindings.is_empty(), enabled);
        }

        assert_enabled("Pane > Editor", true);
        assert_enabled("Modal > Pane > Editor", true);
        assert_enabled("Pane > Modal > Pane > Editor", true);

        assert_enabled("Pane > Modal", false);
        assert_enabled("Pane > Modal > Editor", false);

        // The binding must not match at the depth of a context above the modal.
        assert_enabled("Pane > Editor > Modal", false);
        assert_enabled("Pane > Modal > Pane > Editor > Modal", false);
    }

    #[test]
    fn test_bindings_for_action() {
        let bindings = [
            KeyBinding::new("ctrl-a", ActionAlpha {}, Some("pane")),
            KeyBinding::new("ctrl-b", ActionBeta {}, Some("editor && mode == full")),
            KeyBinding::new("ctrl-c", ActionGamma {}, Some("workspace")),
            KeyBinding::new("ctrl-a", NoAction {}, Some("pane && active")),
            KeyBinding::new("ctrl-b", NoAction {}, Some("editor")),
        ];

        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        assert_bindings(&keymap, &ActionAlpha {}, &["ctrl-a"]);
        assert_bindings(&keymap, &ActionBeta {}, &[]);
        assert_bindings(&keymap, &ActionGamma {}, &["ctrl-c"]);

        #[track_caller]
        fn assert_bindings(keymap: &Keymap, action: &dyn Action, expected: &[&str]) {
            let actual = keymap
                .bindings_for_action(action)
                .map(|binding| {
                    binding.keystrokes[0]
                        .inner()
                        .unparse(crate::OperatingSystem::Mac)
                })
                .collect::<Vec<_>>();
            assert_eq!(actual, expected, "{:?}", action);
        }
    }

    #[test]
    fn test_targeted_unbind_ignores_target_context() {
        let bindings = [
            KeyBinding::new("tab", ActionAlpha {}, Some("Editor")),
            KeyBinding::new("tab", ActionBeta {}, Some("Editor && showing_completions")),
            KeyBinding::new(
                "tab",
                Unbind("test_only::ActionAlpha".into()),
                Some("Editor && edit_prediction"),
            ),
        ];

        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        let (result, pending) = keymap.bindings_for_input(
            &[Keystroke::parse("tab").unwrap()],
            &[KeyContext::parse("Editor showing_completions edit_prediction").unwrap()],
        );

        assert!(!pending);
        assert_eq!(result.len(), 1);
        assert!(result[0].action.partial_eq(&ActionBeta {}));
    }

    #[test]
    fn test_bindings_for_action_keeps_binding_for_narrower_targeted_unbind() {
        let bindings = [
            KeyBinding::new("tab", ActionAlpha {}, Some("Editor")),
            KeyBinding::new(
                "tab",
                Unbind("test_only::ActionAlpha".into()),
                Some("Editor && edit_prediction"),
            ),
            KeyBinding::new("tab", ActionBeta {}, Some("Editor && showing_completions")),
        ];

        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        assert_bindings(&keymap, &ActionAlpha {}, &["tab"]);
        assert_bindings(&keymap, &ActionBeta {}, &["tab"]);

        #[track_caller]
        fn assert_bindings(keymap: &Keymap, action: &dyn Action, expected: &[&str]) {
            let actual = keymap
                .bindings_for_action(action)
                .map(|binding| {
                    binding.keystrokes[0]
                        .inner()
                        .unparse(crate::OperatingSystem::Mac)
                })
                .collect::<Vec<_>>();
            assert_eq!(actual, expected, "{:?}", action);
        }
    }

    #[test]
    fn test_bindings_for_action_removes_binding_for_broader_targeted_unbind() {
        let bindings = [
            KeyBinding::new("tab", ActionAlpha {}, Some("Editor && edit_prediction")),
            KeyBinding::new(
                "tab",
                Unbind("test_only::ActionAlpha".into()),
                Some("Editor"),
            ),
        ];

        let mut keymap = Keymap::default();
        keymap.add_bindings(bindings);

        assert!(keymap.bindings_for_action(&ActionAlpha {}).next().is_none());
    }

    #[test]
    fn test_source_precedence_sorting() {
        // KeybindSource precedence: User (0) > Vim (1) > Base (2) > Default (3)
        // Test that user keymaps take precedence over default keymaps at the same context depth
        let mut keymap = Keymap::default();

        // Add a default keymap binding first
        let mut default_binding = KeyBinding::new("cmd-r", ActionAlpha {}, Some("Editor"));
        default_binding.set_meta(KeyBindingMetaIndex(3)); // Default source
        keymap.add_bindings([default_binding]);

        // Add a user keymap binding
        let mut user_binding = KeyBinding::new("cmd-r", ActionBeta {}, Some("Editor"));
        user_binding.set_meta(KeyBindingMetaIndex(0)); // User source
        keymap.add_bindings([user_binding]);

        // Test with Editor context stack
        let (result, _) = keymap.bindings_for_input(
            &[Keystroke::parse("cmd-r").unwrap()],
            &[KeyContext::parse("Editor").unwrap()],
        );

        // User binding should take precedence over default binding
        assert_eq!(result.len(), 2);
        assert!(result[0].action.partial_eq(&ActionBeta {}));
        assert!(result[1].action.partial_eq(&ActionAlpha {}));
    }

    #[test]
    fn test_possible_next_bindings_exclude_null_bindings() {
        let keymap = Keymap::new(vec![
            KeyBinding::new("ctrl-k a", ActionAlpha {}, Some("Editor")),
            KeyBinding::new("ctrl-k b", ActionBeta {}, Some("Editor")),
            KeyBinding::new("ctrl-k a", NoAction {}, Some("Editor")),
        ]);

        let bindings = keymap.possible_next_bindings_for_input(
            &[Keystroke::parse("ctrl-k").unwrap()],
            &[KeyContext::parse("Editor").unwrap()],
        );
        assert_eq!(
            describe_bindings(&bindings),
            vec![("ctrl-k b".to_string(), "test_only::ActionBeta")]
        );
    }

    #[test]
    fn test_possible_next_bindings_exclude_unbound_bindings() {
        let keymap = Keymap::new(vec![
            KeyBinding::new("ctrl-k a", ActionAlpha {}, Some("Editor")),
            KeyBinding::new("ctrl-k b", ActionBeta {}, Some("Editor")),
            KeyBinding::new(
                "ctrl-k a",
                Unbind("test_only::ActionAlpha".into()),
                Some("Editor"),
            ),
        ]);

        let bindings = keymap.possible_next_bindings_for_input(
            &[Keystroke::parse("ctrl-k").unwrap()],
            &[KeyContext::parse("Editor").unwrap()],
        );
        assert_eq!(
            describe_bindings(&bindings),
            vec![("ctrl-k b".to_string(), "test_only::ActionBeta")]
        );
    }

    #[test]
    fn test_possible_next_bindings_keep_user_binding_over_base_keymap_null() {
        const USER: KeyBindingMetaIndex = KeyBindingMetaIndex(0);
        const BASE: KeyBindingMetaIndex = KeyBindingMetaIndex(2);
        const DEFAULT: KeyBindingMetaIndex = KeyBindingMetaIndex(3);

        let mut keymap = Keymap::default();
        keymap.add_bindings([
            KeyBinding::new("ctrl-k a", ActionAlpha {}, Some("Editor")).with_meta(DEFAULT),
            KeyBinding::new("ctrl-k a", NoAction {}, Some("Editor")).with_meta(BASE),
            KeyBinding::new("ctrl-k a", ActionBeta {}, Some("Editor")).with_meta(USER),
        ]);

        let bindings = keymap.possible_next_bindings_for_input(
            &[Keystroke::parse("ctrl-k").unwrap()],
            &[KeyContext::parse("Editor").unwrap()],
        );
        assert_eq!(
            describe_bindings(&bindings),
            vec![("ctrl-k a".to_string(), "test_only::ActionBeta")]
        );
    }

    #[test]
    fn test_possible_next_bindings_apply_disabling_by_context() {
        let keymap = Keymap::new(vec![
            KeyBinding::new("ctrl-k a", ActionAlpha {}, Some("Workspace")),
            KeyBinding::new("ctrl-k a", ActionBeta {}, Some("Editor")),
            KeyBinding::new("ctrl-k b", ActionGamma {}, Some("Editor")),
            // Only removes the editor binding, so the workspace binding still dispatches.
            KeyBinding::new(
                "ctrl-k a",
                Unbind("test_only::ActionBeta".into()),
                Some("Editor"),
            ),
            // Doesn't apply because `Terminal` isn't in the context stack.
            KeyBinding::new("ctrl-k b", NoAction {}, Some("Terminal")),
        ]);

        let bindings = keymap.possible_next_bindings_for_input(
            &[Keystroke::parse("ctrl-k").unwrap()],
            &[
                KeyContext::parse("Workspace").unwrap(),
                KeyContext::parse("Editor").unwrap(),
            ],
        );
        assert_eq!(
            describe_bindings(&bindings),
            vec![
                ("ctrl-k b".to_string(), "test_only::ActionGamma"),
                ("ctrl-k a".to_string(), "test_only::ActionAlpha"),
            ]
        );
    }

    #[test]
    fn test_possible_next_bindings_exclude_longer_chord_disabled_in_deeper_context() {
        let keymap = Keymap::new(vec![
            KeyBinding::new("space w w", ActionAlpha {}, Some("Workspace")),
            KeyBinding::new("space w x", ActionBeta {}, Some("Workspace")),
            KeyBinding::new("space w w", NoAction {}, Some("AgentPanel")),
        ]);
        let context_stack = [
            KeyContext::parse("Workspace").unwrap(),
            KeyContext::parse("AgentPanel").unwrap(),
        ];

        for input in ["space", "space w"] {
            let input = input
                .split(' ')
                .map(|keystroke| Keystroke::parse(keystroke).unwrap())
                .collect::<Vec<_>>();
            let bindings = keymap.possible_next_bindings_for_input(&input, &context_stack);
            assert_eq!(
                describe_bindings(&bindings),
                vec![("space w x".to_string(), "test_only::ActionBeta")]
            );
        }
    }

    #[test]
    fn test_possible_next_bindings_exclude_disabled_bindings_with_typed_input() {
        // Option-S reports both its physical key and the character it produced, so typed input
        // matches bindings written with either.
        let typed_input = [Keystroke::parse("alt-s->ß").unwrap()];
        let keymap = Keymap::new(vec![
            KeyBinding::new("ß a", ActionAlpha {}, None),
            KeyBinding::new("alt-s a", NoAction {}, None),
        ]);
        assert!(
            keymap
                .possible_next_bindings_for_input(&typed_input, &[])
                .is_empty()
        );

        // Cross-check against dispatch of the same typed input.
        let typed_then_a = [
            Keystroke::parse("alt-s->ß").unwrap(),
            Keystroke::parse("a").unwrap(),
        ];
        let (dispatched, _) = keymap.bindings_for_input(&typed_then_a, &[]);
        assert!(dispatched.is_empty());
    }

    #[test]
    fn typed_characters_match_bindings_without_the_modifiers_that_produced_them() {
        for (typed, binding, matches) in [
            // Option or Alt types a character.
            ("alt-s->ß", "ß", true),
            // AltGr is reported as ctrl-alt.
            ("ctrl-alt-q->@", "@", true),
            ("ctrl-alt-q->@", "ctrl-@", false),
            ("ctrl-alt-q->@", "ctrl-alt-q", true),
            // Without Alt, Control is part of the shortcut.
            ("ctrl-;->ö", "ctrl-ö", true),
            ("ctrl-;->ö", "ö", false),
            ("ctrl-;->ö", "ctrl-;", true),
            ("cmd-;->ö", "cmd-ö", true),
            ("cmd-;->ö", "ö", false),
        ] {
            let typed = [Keystroke::parse(typed).unwrap()];
            let matched = KeyBinding::new(binding, ActionAlpha {}, None).match_keystrokes(&typed);
            assert_eq!(matched, matches.then_some(false), "{typed:?} {binding}");
        }
    }

    fn describe_bindings(bindings: &[KeyBinding]) -> Vec<(String, &'static str)> {
        bindings
            .iter()
            .map(|binding| {
                (
                    binding
                        .keystrokes()
                        .iter()
                        .map(|keystroke| keystroke.inner().unparse(crate::OperatingSystem::Mac))
                        .collect::<Vec<_>>()
                        .join(" "),
                    binding.action().name(),
                )
            })
            .collect()
    }
}
