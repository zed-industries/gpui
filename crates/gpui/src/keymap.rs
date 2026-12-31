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

/// Whether `disabling_binding` is a `null` or `Unbind` that applies to `binding`, given that both
/// match the same input and that `disabling_binding` has higher precedence.
fn disables(disabling_binding: &KeyBinding, binding: &KeyBinding) -> bool {
    // Smaller is stronger. Bindings without a meta are treated as user bindings.
    let source = |binding: &KeyBinding| binding.meta.map_or(0, |meta| meta.0);
    if source(binding) < source(disabling_binding) {
        return false;
    }

    is_no_action(&*disabling_binding.action)
        || disabling_binding.keystrokes == binding.keystrokes
            && disabling_binding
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

                    if disables(disabled_binding, binding)
                        && disabled_binding_matches_context(disabled_binding, binding)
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
    /// If a binding has been disabled with `"x": null` or [`Unbind`] it will not be returned. Both
    /// are evaluated with the same precedence rules so you can disable a rule in a given context
    /// only. They only disable bindings from sources with equal or weaker precedence: a base keymap
    /// null hides default bindings, but user bindings still apply. The [`KeyBindingMetaIndex`] is
    /// the source, where a smaller index is stronger and a binding without one is a user binding.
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

        // Sorted by precedence, so these outrank the bindings that follow. One that is itself
        // disabled can stay: whatever disabled it also disables everything it would.
        let mut disabling_bindings: Vec<&KeyBinding> = Vec::new();
        matched_bindings.retain(|&mut (_, binding)| {
            if is_no_action(&*binding.action) || is_unbind(&*binding.action) {
                disabling_bindings.push(binding);
                return false;
            }
            !disabling_bindings
                .iter()
                .any(|disabling_binding| disables(disabling_binding, binding))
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
mod property_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate as gpui;
    use gpui::{NoAction, Unbind};

    actions!(test_only, [ActionAlpha, ActionBeta, ActionGamma]);

    const USER: KeyBindingMetaIndex = KeyBindingMetaIndex(0);
    const VIM: KeyBindingMetaIndex = KeyBindingMetaIndex(1);
    const BASE: KeyBindingMetaIndex = KeyBindingMetaIndex(2);
    const DEFAULT: KeyBindingMetaIndex = KeyBindingMetaIndex(3);

    /// Parses contexts from the root to the focused element, like `Workspace > Editor`.
    fn context_stack(source: &str) -> Vec<KeyContext> {
        source
            .split(" > ")
            .map(|context| KeyContext::parse(context).unwrap())
            .collect()
    }

    fn keystrokes(source: &'static str) -> Vec<Keystroke> {
        source
            .split(' ')
            .map(|keystroke| Keystroke::parse(keystroke).unwrap())
            .collect()
    }

    /// Asserts which actions `tab` runs, highest precedence first.
    #[track_caller]
    fn assert_tab_runs<const N: usize>(
        contexts: &str,
        bindings: [KeyBinding; N],
        expected: &[&dyn Action],
    ) {
        let (resolved, _) = Keymap::new(bindings.into())
            .bindings_for_input(&keystrokes("tab"), &context_stack(contexts));
        let actual = resolved
            .iter()
            .map(|binding| binding.action().name())
            .collect::<Vec<_>>();
        let expected = expected
            .iter()
            .map(|action| action.name())
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_deepest_then_latest_binding_wins() {
        let alpha = |context| KeyBinding::new("tab", ActionAlpha, context);
        let beta = |context| KeyBinding::new("tab", ActionBeta, context);
        let (workspace, editor) = (Some("Workspace"), Some("Editor"));

        let contexts = "Workspace > Editor";
        assert_tab_runs(
            contexts,
            [alpha(editor), beta(workspace)],
            &[&ActionAlpha, &ActionBeta],
        );
        assert_tab_runs(
            contexts,
            [alpha(editor), beta(editor)],
            &[&ActionBeta, &ActionAlpha],
        );
        // A binding without a context counts as deepest.
        assert_tab_runs(
            contexts,
            [alpha(None), beta(workspace)],
            &[&ActionAlpha, &ActionBeta],
        );
    }

    #[test]
    fn test_null_disables_bindings_it_outranks() {
        let alpha = |context| KeyBinding::new("tab", ActionAlpha, Some(context));
        let null = |context| KeyBinding::new("tab", NoAction, context);

        let contexts = "Workspace > Editor";
        assert_tab_runs(contexts, [alpha("Editor"), null(Some("Editor"))], &[]);
        assert_tab_runs(contexts, [alpha("Workspace"), null(Some("Editor"))], &[]);
        assert_tab_runs(contexts, [alpha("Editor"), null(None)], &[]);
        assert_tab_runs(
            contexts,
            [alpha("Editor"), null(Some("Workspace"))],
            &[&ActionAlpha],
        );

        let only_in_full_mode = || [alpha("Editor"), null(Some("Editor && mode == full"))];
        assert_tab_runs("Editor mode=full", only_in_full_mode(), &[]);
        assert_tab_runs("Editor", only_in_full_mode(), &[&ActionAlpha]);
    }

    #[test]
    fn test_null_disables_equal_or_weaker_sources_only() {
        let alpha = |context| KeyBinding::new("tab", ActionAlpha, Some(context));
        let null = || KeyBinding::new("tab", NoAction, Some("Editor"));

        assert_tab_runs(
            "Editor",
            [alpha("Editor").with_meta(DEFAULT), null().with_meta(BASE)],
            &[],
        );
        // Even if the null matches deeper.
        assert_tab_runs(
            "Workspace > Editor",
            [null().with_meta(BASE), alpha("Workspace").with_meta(USER)],
            &[&ActionAlpha],
        );
        assert_tab_runs(
            "Editor",
            [
                alpha("Editor").with_meta(DEFAULT),
                null().with_meta(BASE),
                KeyBinding::new("tab", ActionBeta, Some("Editor")).with_meta(VIM),
            ],
            &[&ActionBeta],
        );
    }

    #[test]
    fn test_unbind_disables_equal_or_weaker_sources_only() {
        let alpha = || KeyBinding::new("tab", ActionAlpha, Some("Workspace"));
        let unbind = || {
            KeyBinding::new(
                "tab",
                Unbind("test_only::ActionAlpha".into()),
                Some("Editor"),
            )
        };
        let null = || KeyBinding::new("tab", NoAction, Some("Editor"));

        let contexts = "Workspace > Editor";
        assert_tab_runs(
            contexts,
            [alpha().with_meta(BASE), unbind().with_meta(BASE)],
            &[],
        );
        assert_tab_runs(
            contexts,
            [alpha().with_meta(USER), unbind().with_meta(BASE)],
            &[&ActionAlpha],
        );

        // A null never brings back what an `Unbind` disables.
        for null_source in [USER, VIM, BASE, DEFAULT] {
            assert_tab_runs(
                contexts,
                [
                    alpha().with_meta(BASE),
                    unbind().with_meta(BASE),
                    null().with_meta(null_source),
                ],
                &[],
            );
        }
    }

    #[test]
    fn test_unbind_disables_only_the_named_action() {
        assert_tab_runs(
            "Editor showing_completions edit_prediction",
            [
                KeyBinding::new("tab", ActionAlpha, Some("Editor")),
                KeyBinding::new("tab", ActionBeta, Some("Editor && showing_completions")),
                KeyBinding::new(
                    "tab",
                    Unbind("test_only::ActionAlpha".into()),
                    Some("Editor && edit_prediction"),
                ),
            ],
            &[&ActionBeta],
        );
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

        // Another binding that starts with the same key can still dispatch.
        // https://github.com/zed-industries/zed/issues/30259
        let keymap = Keymap::new(vec![
            KeyBinding::new("ctrl-k x", ActionAlpha, Some("Workspace")),
            KeyBinding::new("ctrl-k y", ActionAlpha, Some("Workspace")),
            null("Editor"),
        ]);
        assert_waits_for_longer_binding(&keymap, true);

        // Precedence decides what a null disables, not the order alone.
        let keymap = Keymap::new(vec![
            null("Editor"),
            KeyBinding::new("ctrl-k x", ActionAlpha, Some("Workspace")),
        ]);
        assert_waits_for_longer_binding(&keymap, false);
    }

    #[test]
    fn test_bindings_for_action_leave_out_disabled_bindings() {
        #[track_caller]
        fn assert_listed(bindings: [KeyBinding; 2], expected: bool) {
            let keymap = Keymap::new(bindings.into());
            let listed = keymap.bindings_for_action(&ActionAlpha).next().is_some();
            assert_eq!(listed, expected);
        }
        let alpha = |context| KeyBinding::new("tab", ActionAlpha, Some(context));
        let null = |context| KeyBinding::new("tab", NoAction, Some(context));
        let unbind = |context| {
            KeyBinding::new(
                "tab",
                Unbind("test_only::ActionAlpha".into()),
                Some(context),
            )
        };

        // Only if they are disabled in every context they match.
        assert_listed([alpha("Editor && active"), null("Editor")], false);
        assert_listed([alpha("Editor"), null("Editor && active")], true);
        assert_listed([alpha("Editor && active"), unbind("Editor")], false);
        assert_listed([alpha("Editor"), unbind("Editor && active")], true);

        assert_listed([null("Editor"), alpha("Editor")], true);
        assert_listed(
            [
                alpha("Editor").with_meta(BASE),
                null("Editor").with_meta(DEFAULT),
            ],
            true,
        );
        assert_listed(
            [
                alpha("Editor").with_meta(BASE),
                unbind("Editor").with_meta(DEFAULT),
            ],
            true,
        );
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
    fn test_possible_next_bindings() {
        #[track_caller]
        fn assert_next(keymap: &Keymap, input: &'static str, expected: &[&str]) {
            let next = keymap.possible_next_bindings_for_input(
                &keystrokes(input),
                &context_stack("Workspace > Editor"),
            );
            let actual = next
                .iter()
                .map(|binding| {
                    let keystrokes = binding.keystrokes().iter();
                    let keystrokes = keystrokes
                        .map(|keystroke| keystroke.inner().unparse(crate::OperatingSystem::Mac))
                        .collect::<Vec<_>>();
                    format!("{}: {}", keystrokes.join(" "), binding.action().name())
                })
                .collect::<Vec<_>>();
            assert_eq!(actual, expected);
        }

        // Leaves out disabled bindings, and sorts by precedence.
        let keymap = Keymap::new(vec![
            KeyBinding::new("ctrl-k a", ActionAlpha, Some("Workspace")),
            KeyBinding::new("ctrl-k a", ActionBeta, Some("Editor")),
            KeyBinding::new("ctrl-k b", ActionGamma, Some("Editor")),
            KeyBinding::new("ctrl-k c", ActionGamma, Some("Workspace")),
            KeyBinding::new(
                "ctrl-k a",
                Unbind("test_only::ActionBeta".into()),
                Some("Editor"),
            ),
            KeyBinding::new("ctrl-k b", NoAction, Some("Terminal")),
            KeyBinding::new("ctrl-k c", NoAction, Some("Editor")),
        ]);
        assert_next(
            &keymap,
            "ctrl-k",
            &[
                "ctrl-k b: test_only::ActionGamma",
                "ctrl-k a: test_only::ActionAlpha",
            ],
        );

        // Leaves out bindings that can't be reached because a shorter one runs first.
        let keymap = Keymap::new(vec![
            KeyBinding::new("ctrl-k x y", ActionAlpha, Some("Editor")),
            KeyBinding::new("ctrl-k x", ActionBeta, Some("Editor")),
            KeyBinding::new("ctrl-j x", ActionAlpha, Some("Editor")),
            KeyBinding::new("ctrl-j", ActionBeta, Some("Editor")),
        ]);
        assert_next(&keymap, "ctrl-k", &["ctrl-k x: test_only::ActionBeta"]);
        assert_next(&keymap, "ctrl-j", &[]);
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
}
