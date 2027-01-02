//! Controls inside controls, for iOS accessibility.
//!
//! GPUI's core nests controls: `A11yNodeBuilder::push` makes a node a child of the
//! node on top of the stack, so a button can hold another button.
//!
//! `accesskit_ios` makes every node that has an action, a value or a toggled
//! state a *leaf* accessibility element and hides its descendants (its
//! `filter_for_is_accessibility_element` and `accessibilityElements`): UIKit
//! cannot nest accessibility elements, and the descendants are meant to be only
//! the leaf's label. Android's adapter keeps them. So on iOS, a control nested
//! in another control is missing from VoiceOver, Switch Control and XCUITest
//! unless the tree is rewritten first. The module has no UIKit code, so it is
//! also compiled and tested on every host.
//!
//! [`lift_nested_controls`] rewrites the `children` lists of a [`TreeUpdate`] so
//! that what iOS can show, it shows: the outer control stays an element with its
//! own label, and every descendant that carries something (a label, a value, an
//! action, or descendants that do) becomes a following sibling of it, with its
//! own frame. Node ids, roles, labels, actions and bounds are untouched (bounds
//! are window-absolute, so a new parent moves nothing), so action requests
//! reach the same handlers.
//!
//! What stays under the outer control is only what feeds its label. `accesskit_ios`
//! reads an element's `accessibilityLabel` from the node's own `label` when it
//! has one, and only otherwise (`accesskit_consumer::Node::write_label`) from
//! the `Label` and `Image` descendants, reached through generic containers, of a
//! node whose role is a button, check box, default button, link, menu item,
//! menu item check box, menu item radio or radio button (a tab, a switch or a
//! text field never reads its descendants). So:
//!
//! - an outer control without a label of its own, and of one of those roles,
//!   keeps its `Label`, `Image` and `TextRun` children and the generic
//!   containers around them (they are its label); controls and other groups
//!   come out;
//! - any other outer control (it has its own label, or its role never reads its
//!   descendants) would lose its text children to the hiding, so they come out
//!   too, as Android lists them: `Label`s and `TextRun`s, generic containers
//!   and groups that carry something, and an `Image` only when it has a label,
//!   description or value of its own (a bare icon carries nothing).
//!
//! Always staying: hidden nodes, anything that carries nothing, and the runs of
//! a `Label` or `TextRun` leaf (its text is its value; runs are no elements).
//!
//! GPUI sends the whole tree with every update (`tree` is set and `nodes` has
//! every node), so the rewrite needs no state. An update without `tree` (a
//! partial one, which GPUI does not send) is passed through unchanged: the
//! rewritten lists of an earlier update could not be reconciled with it.

use accesskit::{Action, Node, NodeId, Role, TreeUpdate};
use std::collections::HashMap;

/// The actions `accesskit_ios` counts as "interactive" (everything but the
/// scroll ones): a node that supports one of them is a leaf element.
const INTERACTIVE_ACTIONS: [Action; 10] = [
    Action::Click,
    Action::Focus,
    Action::Increment,
    Action::Decrement,
    Action::Expand,
    Action::Collapse,
    Action::CustomAction,
    Action::ReplaceSelectedText,
    Action::SetTextSelection,
    Action::SetValue,
];

fn has_interactive_action(node: &Node) -> bool {
    INTERACTIVE_ACTIONS
        .iter()
        .any(|action| node.supports_action(*action))
}

/// Whether `accesskit_ios` hides this node's descendants: its own interaction
/// semantics make it a leaf element (`filters.rs`, after `common_filter`, which
/// passes over hidden, generic-container, text-run and graft nodes unless the
/// node has the focus).
fn is_leaf(node: &Node, focused: bool) -> bool {
    if !focused
        && (node.is_hidden()
            || node.tree_id().is_some()
            || matches!(node.role(), Role::GenericContainer | Role::TextRun))
    {
        return false;
    }
    has_interactive_action(node)
        || node.toggled().is_some()
        || node.value().is_some()
        || node.numeric_value().is_some()
}

/// Whether the node itself is something VoiceOver can focus: a label, a
/// description, a value, a toggled state or an action.
fn is_focusable(node: &Node) -> bool {
    node.label().is_some()
        || node.description().is_some()
        || node.value().is_some()
        || node.numeric_value().is_some()
        || node.toggled().is_some()
        || has_interactive_action(node)
}

/// Whether a `Label`, `Image` or `TextRun` child is text (or a picture) rather
/// than a control of its own.
fn is_label_part(node: &Node) -> bool {
    matches!(node.role(), Role::Label | Role::Image | Role::TextRun)
        && !has_interactive_action(node)
        && node.toggled().is_none()
}

/// Whether `accesskit_consumer` builds this node's label from its `Label` and
/// `Image` descendants (`Node::labelled_by`), when it has no label of its own.
fn reads_descendants_for_label(node: &Node) -> bool {
    matches!(
        node.role(),
        Role::Button
            | Role::CheckBox
            | Role::DefaultButton
            | Role::Link
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::RadioButton
    ) && node.labelled_by().is_empty()
}

/// Whether the text children of leaf `node` are its accessibility label, so
/// they must stay inside it: it has no label of its own (an empty one counts,
/// `accesskit_consumer` writes it as it is) and its role reads its descendants.
/// Text nodes keep their own runs: a `Label` leaf (it has a value) is read from
/// that value, and its `TextRun`s are not elements on iOS.
fn text_children_are_label(node: &Node) -> bool {
    matches!(node.role(), Role::Label | Role::TextRun)
        || (node.label().is_none() && reads_descendants_for_label(node))
}

struct Lift<'a> {
    nodes: &'a [(NodeId, Node)],
    index: HashMap<NodeId, usize>,
    focus: NodeId,
    /// The children lists being rewritten, by node index.
    children: Vec<Vec<NodeId>>,
    /// Memo of [`Lift::carries`]: 0 unknown, 1 no, 2 yes.
    carries: Vec<u8>,
}

impl Lift<'_> {
    /// Whether the node or something under it is visible to an assistive
    /// technology: not hidden, and focusable itself or with a descendant that is.
    fn carries(&mut self, i: usize) -> bool {
        match self.carries[i] {
            1 => return false,
            2 => return true,
            _ => {}
        }
        // Mark before descending: a (broken) cycle reads as "carries nothing".
        self.carries[i] = 1;
        let nodes = self.nodes;
        let node = &nodes[i].1;
        let result = !node.is_hidden() && {
            is_focusable(node) || {
                let kids = self.children[i].clone();
                kids.into_iter().any(|kid| match self.index.get(&kid) {
                    Some(&k) => self.carries(k),
                    None => false,
                })
            }
        };
        self.carries[i] = if result { 2 } else { 1 };
        result
    }

    /// Takes the descendants of leaf `i` that iOS would hide and that carry
    /// something out of its children (looking through generic containers),
    /// in document order. `label_is_text` is [`text_children_are_label`] of the
    /// leaf: its `Label`, `Image` and `TextRun` children (and the generic
    /// containers around them) stay then.
    fn extract(&mut self, i: usize, label_is_text: bool, out: &mut Vec<NodeId>) {
        let kids = std::mem::take(&mut self.children[i]);
        let mut keep = Vec::with_capacity(kids.len());
        for kid in kids {
            let Some(&k) = self.index.get(&kid) else {
                keep.push(kid);
                continue;
            };
            let node = &self.nodes[k].1;
            if node.is_hidden() {
                keep.push(kid);
            } else if is_label_part(node) {
                if !label_is_text && self.carries(k) {
                    out.push(kid);
                } else {
                    keep.push(kid);
                }
            } else if node.role() == Role::GenericContainer && label_is_text {
                // A wrapper: stays (its labels still label the leaf), but the
                // controls inside it come out.
                keep.push(kid);
                self.extract(k, label_is_text, out);
            } else if self.carries(k) {
                out.push(kid);
            } else {
                keep.push(kid);
            }
        }
        self.children[i] = keep;
    }

    /// Pushes `id` into `out`, then what `id` hides if it is a leaf, each of
    /// which can in turn be a leaf with controls of its own.
    fn push_with_lifted(&mut self, id: NodeId, out: &mut Vec<NodeId>) {
        out.push(id);
        let Some(&i) = self.index.get(&id) else {
            return;
        };
        if !is_leaf(&self.nodes[i].1, id == self.focus) || self.children[i].is_empty() {
            return;
        }
        let label_is_text = text_children_are_label(&self.nodes[i].1);
        let mut lifted = Vec::new();
        self.extract(i, label_is_text, &mut lifted);
        for lifted_id in lifted {
            self.push_with_lifted(lifted_id, out);
        }
    }
}

/// Rewrites `update`'s `children` lists as described in the module docs.
pub(crate) fn lift_nested_controls(update: &mut TreeUpdate) {
    let Some(root) = update.tree.as_ref().map(|tree| tree.root) else {
        return;
    };
    let focus = update.focus;
    // Most frames' trees have leaves with children (every label-bearing
    // button); the work below is linear in the nodes.
    let has_hidden_children = update
        .nodes
        .iter()
        .any(|(id, node)| !node.children().is_empty() && is_leaf(node, *id == focus));
    if !has_hidden_children {
        return;
    }

    let (children, changed) = {
        let nodes = &update.nodes;
        let index: HashMap<NodeId, usize> = nodes
            .iter()
            .enumerate()
            .map(|(i, (id, _))| (*id, i))
            .collect();
        let Some(&root_index) = index.get(&root) else {
            return;
        };
        let mut lift = Lift {
            nodes,
            index,
            focus,
            children: nodes
                .iter()
                .map(|(_, node)| node.children().to_vec())
                .collect(),
            carries: vec![0; nodes.len()],
        };

        // Top-down: a node's list is rebuilt before its children's, so a
        // control lifted into a list that is itself a leaf's child gets lifted
        // again where it lands.
        let mut seen = vec![false; nodes.len()];
        let mut stack = vec![root_index];
        while let Some(p) = stack.pop() {
            if std::mem::replace(&mut seen[p], true) {
                continue;
            }
            let kids = std::mem::take(&mut lift.children[p]);
            let mut out = Vec::with_capacity(kids.len());
            for kid in kids {
                lift.push_with_lifted(kid, &mut out);
            }
            for kid in out.iter().rev() {
                if let Some(&k) = lift.index.get(kid) {
                    stack.push(k);
                }
            }
            lift.children[p] = out;
        }
        // A list changed when controls came into it (a leaf's parent) or went
        // out of it (the leaf).
        let changed: Vec<bool> = nodes
            .iter()
            .zip(&lift.children)
            .map(|((_, node), list)| list != node.children())
            .collect();
        (lift.children, changed)
    };

    let mut children = children;
    for (i, (_, node)) in update.nodes.iter_mut().enumerate() {
        if changed[i] {
            node.set_children(std::mem::take(&mut children[i]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use accesskit::{TreeId, TreeInfo};

    const ROOT: NodeId = NodeId(0);

    fn button(label: &str, children: &[u64]) -> Node {
        let mut node = Node::new(Role::Button);
        node.set_label(label);
        node.add_action(Action::Click);
        node.set_children(children.iter().map(|c| NodeId(*c)).collect::<Vec<_>>());
        node
    }

    /// A button without a label of its own: iOS reads its label from its text
    /// children.
    fn unlabeled_button(children: &[u64]) -> Node {
        let mut node = Node::new(Role::Button);
        node.add_action(Action::Click);
        node.set_children(children.iter().map(|c| NodeId(*c)).collect::<Vec<_>>());
        node
    }

    fn plain(role: Role, children: &[u64]) -> Node {
        let mut node = Node::new(role);
        node.set_children(children.iter().map(|c| NodeId(*c)).collect::<Vec<_>>());
        node
    }

    fn label(text: &str) -> Node {
        let mut node = Node::new(Role::Label);
        node.set_value(text);
        node
    }

    fn update(nodes: Vec<(u64, Node)>) -> TreeUpdate {
        TreeUpdate {
            nodes: nodes.into_iter().map(|(id, n)| (NodeId(id), n)).collect(),
            tree: Some(TreeInfo::new(ROOT)),
            tree_id: TreeId::ROOT,
            focus: ROOT,
        }
    }

    fn kids(update: &TreeUpdate, id: u64) -> Vec<u64> {
        update
            .nodes
            .iter()
            .find(|(i, _)| *i == NodeId(id))
            .unwrap()
            .1
            .children()
            .iter()
            .map(|c| c.0)
            .collect()
    }

    /// Every node is still reachable from the root exactly once.
    fn assert_tree(update: &TreeUpdate) {
        let mut seen = std::collections::HashSet::new();
        let mut stack = vec![ROOT];
        while let Some(id) = stack.pop() {
            assert!(seen.insert(id), "{id:?} is reachable twice");
            let node = &update.nodes.iter().find(|(i, _)| *i == id).unwrap().1;
            stack.extend(node.children().iter().copied());
        }
        assert_eq!(seen.len(), update.nodes.len(), "a node became unreachable");
    }

    #[test]
    fn search_bar_camera_and_back_become_siblings() {
        // root > search bar (button, no label of its own) > [camera button, back
        // button, placeholder label]
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, unlabeled_button(&[2, 3, 4])),
            (2, button("camera", &[])),
            (3, button("back", &[])),
            (4, label("placeholder")),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1, 2, 3]);
        assert_eq!(kids(&tree, 1), [4]); // the label stays: it labels the bar
        assert_tree(&tree);
    }

    #[test]
    fn a_labeled_search_bar_lists_its_placeholder_too() {
        // The bar has a label of its own, so the placeholder does not feed it:
        // it comes out, in document order with the buttons.
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, button("search", &[2, 3, 4])),
            (2, button("camera", &[])),
            (3, label("placeholder")),
            (4, button("back", &[])),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1, 2, 3, 4]);
        assert_eq!(kids(&tree, 1), Vec::<u64>::new());
        assert_tree(&tree);
    }

    #[test]
    fn lifted_controls_keep_their_place_among_siblings() {
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1, 5])),
            (1, button("a", &[2, 3])),
            (2, button("a1", &[])),
            (3, button("a2", &[])),
            (5, button("b", &[])),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1, 2, 3, 5]);
        assert_eq!(kids(&tree, 1), Vec::<u64>::new());
        assert_tree(&tree);
    }

    #[test]
    fn a_chain_of_controls_flattens() {
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, button("outer", &[2])),
            (2, button("middle", &[3])),
            (3, button("inner", &[])),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1, 2, 3]);
        assert_eq!(kids(&tree, 1), Vec::<u64>::new());
        assert_eq!(kids(&tree, 2), Vec::<u64>::new());
        assert_tree(&tree);
    }

    #[test]
    fn controls_inside_a_generic_container_come_out_and_the_container_stays() {
        // card (no label of its own) > [wrapper > [title label, add button]]
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, unlabeled_button(&[2])),
            (2, plain(Role::GenericContainer, &[3, 4])),
            (3, label("title")),
            (4, button("add", &[])),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1, 4]);
        assert_eq!(kids(&tree, 1), [2]);
        assert_eq!(kids(&tree, 2), [3]); // the title still labels the card
        assert_tree(&tree);
    }

    #[test]
    fn a_generic_container_with_text_of_a_labeled_control_comes_out_whole() {
        // card (own label) > [wrapper > [title label, add button], empty wrapper]
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, button("card", &[2, 5])),
            (2, plain(Role::GenericContainer, &[3, 4])),
            (3, label("title")),
            (4, button("add", &[])),
            (5, plain(Role::GenericContainer, &[])),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1, 2]);
        assert_eq!(kids(&tree, 1), [5]); // carries nothing: stays
        assert_eq!(kids(&tree, 2), [3, 4]); // iOS lists a generic container's kids itself
        assert_tree(&tree);
    }

    #[test]
    fn a_group_with_text_comes_out_whole() {
        // card > [group > [price label], empty group]
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, button("card", &[2, 4])),
            (2, plain(Role::Group, &[3])),
            (3, label("price")),
            (4, plain(Role::Group, &[])),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1, 2]);
        assert_eq!(kids(&tree, 1), [4]); // carries nothing: stays
        assert_eq!(kids(&tree, 2), [3]); // the group keeps its own child
        assert_tree(&tree);
    }

    #[test]
    fn hidden_nodes_and_images_without_a_label_stay() {
        let mut hidden = button("hidden", &[]);
        hidden.set_hidden();
        let mut hidden_text = label("hidden text");
        hidden_text.set_hidden();
        let bare_icon = Node::new(Role::Image);
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, button("card", &[2, 3, 4])),
            (2, hidden),
            (3, hidden_text),
            (4, bare_icon),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1]);
        assert_eq!(kids(&tree, 1), [2, 3, 4]);
        assert_tree(&tree);
    }

    #[test]
    fn an_image_with_its_own_label_comes_out_of_a_labeled_control() {
        let mut icon = Node::new(Role::Image);
        icon.set_label("icon");
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, button("card", &[2])),
            (2, icon),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1, 2]);
        assert_eq!(kids(&tree, 1), Vec::<u64>::new());
        assert_tree(&tree);
    }

    #[test]
    fn an_unlabeled_button_keeps_its_labeled_image() {
        // An Image with a label is part of the label of a button without one.
        let mut icon = Node::new(Role::Image);
        icon.set_label("icon");
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, unlabeled_button(&[2])),
            (2, icon),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1]);
        assert_eq!(kids(&tree, 1), [2]);
        assert_tree(&tree);
    }

    #[test]
    fn a_chip_with_a_label_lists_its_badge_and_count() {
        // The nearby filter chip: a button labeled "filter" holding the text
        // "filter" again and a badge "new" (a wrapper around two labels).
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1, 6])),
            (1, button("filter", &[2, 3])),
            (2, label("filter")),
            (3, plain(Role::GenericContainer, &[4, 5])),
            (4, label("new")),
            (5, label("2")),
            (6, button("next", &[])),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1, 2, 3, 6]);
        assert_eq!(kids(&tree, 1), Vec::<u64>::new());
        assert_eq!(kids(&tree, 3), [4, 5]);
        assert_tree(&tree);
    }

    #[test]
    fn an_empty_label_of_its_own_is_still_a_label() {
        // accesskit_consumer writes a label of "" as it is and never reads the
        // descendants then, so the text must come out.
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, button("", &[2])),
            (2, label("text")),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1, 2]);
        assert_tree(&tree);
    }

    #[test]
    fn roles_that_never_read_their_descendants_list_their_text() {
        // A tab and a text field build their label from nothing under them,
        // even without a label of their own.
        let mut tab = Node::new(Role::Tab);
        tab.add_action(Action::Click);
        tab.set_children(vec![NodeId(2)]);
        let mut field = Node::new(Role::TextInput);
        field.set_value("abc");
        field.set_children(vec![NodeId(4)]);
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1, 3])),
            (1, tab),
            (2, label("tab text")),
            (3, field),
            (4, label("placeholder")),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1, 2, 3, 4]);
        assert_tree(&tree);
    }

    #[test]
    fn a_text_node_keeps_its_runs() {
        // A Label leaf (it has a value) with TextRun children: they are not
        // elements on iOS, nothing to lift.
        let mut text = label("hello");
        text.set_children(vec![NodeId(2)]);
        let mut run = Node::new(Role::TextRun);
        run.set_value("hello");
        let mut tree = update(vec![(0, plain(Role::Window, &[1])), (1, text), (2, run)]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1]);
        assert_eq!(kids(&tree, 1), [2]);
        assert_tree(&tree);
    }

    #[test]
    fn a_clickable_label_is_a_control() {
        let mut clickable = label("link-like");
        clickable.add_action(Action::Click);
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, button("card", &[2])),
            (2, clickable),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1, 2]);
        assert_tree(&tree);
    }

    #[test]
    fn a_value_makes_a_leaf_too() {
        // A text field (value) holding a clear button.
        let mut field = Node::new(Role::TextInput);
        field.set_value("abc");
        field.set_children(vec![NodeId(2)]);
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, field),
            (2, button("clear", &[])),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1, 2]);
        assert_tree(&tree);
    }

    #[test]
    fn containers_without_interaction_are_left_alone() {
        // Not a leaf for iOS: its children are already listed by iOS.
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, plain(Role::Group, &[2, 3])),
            (2, button("one", &[])),
            (3, button("two", &[])),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 0), [1]);
        assert_eq!(kids(&tree, 1), [2, 3]);
        assert_tree(&tree);
    }

    #[test]
    fn a_leaf_inside_a_container_inside_a_leaf_lands_in_the_right_list() {
        // root > row > [outer > [inner > [deep]]]: row lists outer, inner, deep.
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, plain(Role::Group, &[2, 5])),
            (2, button("outer", &[3])),
            (3, button("inner", &[4])),
            (4, button("deep", &[])),
            (5, button("next", &[])),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 1), [2, 3, 4, 5]);
        assert_tree(&tree);
    }

    #[test]
    fn partial_updates_and_a_leaf_root_pass_through() {
        let mut partial = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, button("outer", &[2])),
            (2, button("inner", &[])),
        ]);
        partial.tree = None;
        lift_nested_controls(&mut partial);
        assert_eq!(kids(&partial, 1), [2]);

        let mut leaf_root = update(vec![(0, button("root", &[1])), (1, button("kid", &[]))]);
        lift_nested_controls(&mut leaf_root);
        assert_eq!(kids(&leaf_root, 0), [1]); // no parent to lift into
    }

    #[test]
    fn a_tree_that_needs_nothing_is_not_touched() {
        // A button without a label of its own: its title is its label.
        let mut tree = update(vec![
            (0, plain(Role::Window, &[1])),
            (1, unlabeled_button(&[2])),
            (2, label("title")),
        ]);
        lift_nested_controls(&mut tree);
        assert_eq!(kids(&tree, 1), [2]);
        assert_tree(&tree);
    }
}
