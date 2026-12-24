//! Lifecycle operations on a [`LayoutTree`]: creating trees and tabs,
//! allocating pane ids, closing panes/tabs, reordering tabs and empty
//! trees.

use crate::tree::{LayoutTree, Node, PaneId, Tab};

/// Creates a fresh layout with a single tab holding a single pane (id 1,
/// focused) and makes it the active tab.
pub fn new_tree(title: &str) -> LayoutTree {
    LayoutTree {
        tabs: vec![Tab {
            title: title.to_string(),
            root: Node::Pane { id: 1 },
            focused: 1,
        }],
        active_tab: 0,
        next_pane_id: 2,
    }
}

/// Creates an empty layout: no tabs. The renderer's respawn path
/// (`screen`) opens a fresh tab into it, so a persisted window that had
/// zero tabs comes back as a live shell tab instead of a tree holding a
/// pane no session map ever registered.
pub fn empty_tree() -> LayoutTree {
    LayoutTree {
        tabs: Vec::new(),
        active_tab: 0,
        next_pane_id: 2,
    }
}

/// The id the next allocated pane will receive (see [`alloc_pane_id`]).
pub fn next_pane_id(tree: &LayoutTree) -> PaneId {
    tree.next_pane_id
}

/// Raise the tree's pane-id allocator so ids stay unique across trees.
pub fn ensure_next_pane_id(tree: &mut LayoutTree, next: PaneId) {
    if tree.next_pane_id < next {
        tree.next_pane_id = next;
    }
}

/// Allocates a fresh, unique pane id.
pub fn alloc_pane_id(tree: &mut LayoutTree) -> PaneId {
    let id = tree.next_pane_id;
    tree.next_pane_id += 1;
    id
}

/// Appends a new tab with a single focused pane and makes it active.
/// Returns the new tab's index.
pub fn new_tab(tree: &mut LayoutTree, title: &str) -> usize {
    let id = alloc_pane_id(tree);
    tree.tabs.push(Tab {
        title: title.to_string(),
        root: Node::Pane { id },
        focused: id,
    });
    tree.active_tab = tree.tabs.len() - 1;
    tree.active_tab
}

/// Removes tab `tab` (no-op when out of range) and keeps `active_tab` valid:
/// closing a tab before the active one shifts the index down, and the index
/// is clamped when the active tab itself disappears.
pub fn close_tab(tree: &mut LayoutTree, tab: usize) {
    if tab >= tree.tabs.len() {
        return;
    }
    tree.tabs.remove(tab);
    if tree.active_tab > tab {
        tree.active_tab -= 1;
    }
    if tree.active_tab >= tree.tabs.len() {
        tree.active_tab = tree.tabs.len().saturating_sub(1);
    }
}

/// Reorders tabs: moves the tab at `from` to index `to`. Returns `false`
/// (tree unchanged) when either index is out of range or they are equal.
/// The active tab stays the SAME tab via O(1) index arithmetic (zero alloc).
pub fn move_tab(tree: &mut LayoutTree, from: usize, to: usize) -> bool {
    if from == to || from >= tree.tabs.len() || to >= tree.tabs.len() {
        return false;
    }
    let tab = tree.tabs.remove(from);
    tree.tabs.insert(to, tab);
    if tree.active_tab == from {
        tree.active_tab = to;
    } else if from < tree.active_tab && tree.active_tab <= to {
        tree.active_tab -= 1;
    } else if to <= tree.active_tab && tree.active_tab < from {
        tree.active_tab += 1;
    }
    true
}

/// Removes `pane` from tab `tab`. A parent split left with a single child is
/// replaced by that child. Focus moves to the nearest remaining pane: the
/// predecessor in pane id order, or the smallest remaining id when the closed
/// pane had none. If the closed pane was the tab's last one, the whole tab is
/// removed (see [`close_tab`]).
///
/// Returns `Some(())` on success, `None` (tree unchanged) when the tab index
/// or pane id is invalid.
/// Zero-allocation fallback focus finder: returns the largest pane id `< closed`
/// in `node`, or the smallest remaining pane id if none is smaller.
fn fallback_focus(node: &Node, closed: PaneId) -> Option<PaneId> {
    fn walk(
        node: &Node,
        closed: PaneId,
        max_below: &mut Option<PaneId>,
        min_any: &mut Option<PaneId>,
    ) {
        match node {
            Node::Pane { id } => {
                let id = *id;
                if id < closed {
                    *max_below = Some(max_below.map_or(id, |cur| cur.max(id)));
                }
                *min_any = Some(min_any.map_or(id, |cur| cur.min(id)));
            }
            Node::Split { first, second, .. } => {
                walk(first, closed, max_below, min_any);
                walk(second, closed, max_below, min_any);
            }
        }
    }
    let mut max_below = None;
    let mut min_any = None;
    walk(node, closed, &mut max_below, &mut min_any);
    max_below.or(min_any)
}

pub fn close_pane(tree: &mut LayoutTree, tab: usize, pane: PaneId) -> Option<()> {
    if tab >= tree.tabs.len() {
        return None;
    }
    // Placeholder; overwritten by the match below in every branch.
    let old_root = std::mem::replace(&mut tree.tabs[tab].root, Node::Pane { id: pane });
    match remove_pane_rec(old_root, pane) {
        RemoveOutcome::Unchanged(restored) => {
            tree.tabs[tab].root = restored;
            None
        }
        RemoveOutcome::Removed(Some(new_root)) => {
            if let Some(id) = fallback_focus(&new_root, pane) {
                tree.tabs[tab].focused = id;
            }
            tree.tabs[tab].root = new_root;
            Some(())
        }
        RemoveOutcome::Removed(None) => {
            close_tab(tree, tab);
            Some(())
        }
    }
}

enum RemoveOutcome {
    Removed(Option<Node>),
    Unchanged(Node),
}

fn remove_pane_rec(node: Node, pane: PaneId) -> RemoveOutcome {
    match node {
        Node::Pane { id } => {
            if id == pane {
                RemoveOutcome::Removed(None)
            } else {
                RemoveOutcome::Unchanged(node)
            }
        }
        Node::Split {
            axis,
            ratio,
            first,
            second,
        } => match remove_pane_rec(*first, pane) {
            RemoveOutcome::Removed(Some(f)) => RemoveOutcome::Removed(Some(Node::Split {
                axis,
                ratio,
                first: Box::new(f),
                second,
            })),
            RemoveOutcome::Removed(None) => RemoveOutcome::Removed(Some(*second)),
            RemoveOutcome::Unchanged(f) => match remove_pane_rec(*second, pane) {
                RemoveOutcome::Removed(Some(s)) => RemoveOutcome::Removed(Some(Node::Split {
                    axis,
                    ratio,
                    first: Box::new(f),
                    second: Box::new(s),
                })),
                RemoveOutcome::Removed(None) => RemoveOutcome::Removed(Some(f)),
                RemoveOutcome::Unchanged(s) => RemoveOutcome::Unchanged(Node::Split {
                    axis,
                    ratio,
                    first: Box::new(f),
                    second: Box::new(s),
                }),
            },
        },
    }
}

/// Removes `pane` from `node` by value in a single O(N) pass, replacing a
/// split that lost a child with the surviving child. `None` means the subtree
/// is now empty. Also used to detach panes for moves (see [`crate::movepane`]).
pub(crate) fn remove_pane_node(node: Node, pane: PaneId) -> Option<Node> {
    match remove_pane_rec(node, pane) {
        RemoveOutcome::Removed(opt) => opt,
        RemoveOutcome::Unchanged(n) => Some(n),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rect::Axis;
    use crate::tree::{contains_pane, pane_count, pane_ids, split_pane};

    /// 3 panes: root horizontal (1 top | 2 bottom), pane 1 split vertically
    /// into 1 | 3 (so pane 3 sits top-right).
    fn three_panes() -> LayoutTree {
        let mut tree = new_tree("main");
        assert_eq!(split_pane(&mut tree, 0, 1, Axis::Horizontal), Some(2));
        assert_eq!(split_pane(&mut tree, 0, 1, Axis::Vertical), Some(3));
        tree
    }

    #[test]
    fn empty_tree_has_no_tabs_and_fresh_allocator() {
        let tree = empty_tree();
        assert!(tree.tabs.is_empty());
        assert_eq!(next_pane_id(&tree), 2);
        let mut tree = tree;
        assert_eq!(new_tab(&mut tree, "shell"), 0);
        assert_eq!(tree.tabs[0].root, Node::Pane { id: 2 });
    }

    #[test]
    fn new_tree_has_one_focused_pane() {
        let tree = new_tree("main");
        assert_eq!(tree.tabs.len(), 1);
        assert_eq!(tree.active_tab, 0);
        assert_eq!(tree.tabs[0].title, "main");
        assert_eq!(tree.tabs[0].root, Node::Pane { id: 1 });
        assert_eq!(tree.tabs[0].focused, 1);
        assert_eq!(next_pane_id(&tree), 2);
    }

    #[test]
    fn alloc_ids_are_unique_and_increasing() {
        let mut tree = new_tree("t");
        assert_eq!(alloc_pane_id(&mut tree), 2);
        assert_eq!(alloc_pane_id(&mut tree), 3);
        assert_eq!(next_pane_id(&tree), 4);
    }

    #[test]
    fn new_tab_appends_and_activates() {
        let mut tree = three_panes(); // next id: 4
        assert_eq!(new_tab(&mut tree, "second"), 1);
        assert_eq!(tree.tabs.len(), 2);
        assert_eq!(tree.active_tab, 1);
        assert_eq!(tree.tabs[1].title, "second");
        assert_eq!(tree.tabs[1].root, Node::Pane { id: 4 });
        assert_eq!(tree.tabs[1].focused, 4);
        assert_eq!(new_tab(&mut tree, "third"), 2);
        assert_eq!(tree.active_tab, 2);
    }

    #[test]
    fn close_tab_before_active_shifts_index() {
        let mut tree = three_panes();
        new_tab(&mut tree, "second"); // active = 1
        close_tab(&mut tree, 0);
        assert_eq!(tree.tabs.len(), 1);
        assert_eq!(tree.active_tab, 0);
        assert_eq!(tree.tabs[0].title, "second");
    }

    #[test]
    fn close_active_tab_clamps() {
        let mut tree = three_panes();
        new_tab(&mut tree, "second"); // active = 1
        close_tab(&mut tree, 1);
        assert_eq!(tree.active_tab, 0);
        close_tab(&mut tree, 0); // last tab
        assert!(tree.tabs.is_empty());
        assert_eq!(tree.active_tab, 0);
        close_tab(&mut tree, 0); // out of range: no-op
        assert!(tree.tabs.is_empty());
    }

    #[test]
    fn close_pane_collapses_split_and_refocuses_predecessor() {
        let mut tree = three_panes(); // panes 1,2,3 focused on 3
        assert_eq!(close_pane(&mut tree, 0, 3), Some(()));
        assert_eq!(pane_count(&tree.tabs[0].root), 2);
        let mut ids = Vec::new();
        pane_ids(&tree.tabs[0].root, &mut ids);
        assert_eq!(ids, vec![1, 2]);
        // Vertical split collapsed: root is now 1 | 2 horizontally.
        assert_eq!(
            tree.tabs[0].root,
            Node::Split {
                axis: Axis::Horizontal,
                ratio: 0.5,
                first: Box::new(Node::Pane { id: 1 }),
                second: Box::new(Node::Pane { id: 2 })
            }
        );
        assert_eq!(tree.tabs[0].focused, 2); // predecessor of 3
    }

    #[test]
    fn close_pane_falls_back_to_smallest_remaining() {
        let mut tree = three_panes(); // panes 1,2,3
        assert_eq!(close_pane(&mut tree, 0, 1), Some(())); // no predecessor of 1
        let mut ids = Vec::new();
        pane_ids(&tree.tabs[0].root, &mut ids);
        assert_eq!(ids, vec![3, 2]); // pane 3 took pane 1's place
        assert_eq!(tree.tabs[0].focused, 2); // smallest remaining id
        assert_eq!(pane_count(&tree.tabs[0].root), 2);
    }

    #[test]
    fn closing_down_to_one_pane_yields_bare_pane() {
        let mut tree = three_panes();
        close_pane(&mut tree, 0, 3);
        close_pane(&mut tree, 0, 1);
        assert_eq!(tree.tabs[0].root, Node::Pane { id: 2 });
        assert_eq!(tree.tabs[0].focused, 2);
    }

    #[test]
    fn closing_last_pane_removes_tab() {
        let mut tree = three_panes();
        new_tab(&mut tree, "second"); // active = 1, pane 4
        close_pane(&mut tree, 1, 4); // tab 1 had a single pane
        assert_eq!(tree.tabs.len(), 1);
        assert_eq!(tree.active_tab, 0); // clamped after its tab vanished
        close_pane(&mut tree, 0, 1);
        close_pane(&mut tree, 0, 2);
        close_pane(&mut tree, 0, 3); // last pane of the last tab
        assert!(tree.tabs.is_empty());
        assert_eq!(tree.active_tab, 0);
    }

    #[test]
    fn close_pane_invalid_targets_are_noops() {
        let mut tree = three_panes();
        assert_eq!(close_pane(&mut tree, 0, 99), None);
        assert_eq!(close_pane(&mut tree, 5, 1), None);
        assert_eq!(pane_count(&tree.tabs[0].root), 3);
        assert_eq!(tree.tabs[0].focused, 3);
    }

    /// Three single-pane tabs: "a" (pane 1), "b" (pane 2), "c" (pane 3),
    /// with "a" active.
    fn three_tabs() -> LayoutTree {
        let mut tree = new_tree("a");
        assert_eq!(new_tab(&mut tree, "b"), 1);
        assert_eq!(new_tab(&mut tree, "c"), 2);
        tree.active_tab = 0;
        tree
    }

    #[test]
    fn move_tab_forward_carries_the_active_tab() {
        let mut tree = three_tabs(); // active 0 = "a" (pane 1)
        assert!(move_tab(&mut tree, 0, 2));
        let titles: Vec<&str> = tree.tabs.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, vec!["b", "c", "a"]);
        assert_eq!(tree.active_tab, 2); // same tab, new index
        assert!(contains_pane(&tree.tabs[2].root, 1));
    }

    #[test]
    fn move_tab_backward_shifts_the_active_index() {
        let mut tree = three_tabs(); // active 0 = "a"
        assert!(move_tab(&mut tree, 2, 0)); // [c, a, b]
        assert_eq!(tree.tabs[0].title, "c");
        assert_eq!(tree.active_tab, 1); // "a" pushed right
        assert!(contains_pane(&tree.tabs[1].root, 1));
    }

    #[test]
    fn move_tab_reaches_first_and_last() {
        let mut tree = three_tabs();
        assert!(move_tab(&mut tree, 1, 0)); // [b, a, c]
        assert_eq!(tree.tabs[0].title, "b");
        assert!(move_tab(&mut tree, 0, 2)); // [a, c, b]
        assert_eq!(tree.tabs[2].title, "b");
        assert_eq!(tree.tabs.len(), 3);
    }

    #[test]
    fn move_tab_invalid_indices_are_noops() {
        let mut tree = three_tabs();
        assert!(!move_tab(&mut tree, 0, 3));
        assert!(!move_tab(&mut tree, 3, 0));
        assert!(!move_tab(&mut tree, 9, 9));
        assert!(!move_tab(&mut tree, 1, 1));
        let titles: Vec<&str> = tree.tabs.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, vec!["a", "b", "c"]);
        assert_eq!(tree.active_tab, 0);
    }

    #[test]
    fn move_tab_dragging_inactive_past_active_keeps_active_tab() {
        let mut tree = three_tabs();
        tree.active_tab = 1; // "b"
        assert!(move_tab(&mut tree, 2, 0)); // [c, a, b]
        assert_eq!(tree.active_tab, 2);
        assert!(contains_pane(&tree.tabs[2].root, 2));
        // Dragging "a" past it the other way: active follows identity again.
        assert!(move_tab(&mut tree, 1, 2)); // [c, b, a]
        assert_eq!(tree.active_tab, 1);
        assert!(contains_pane(&tree.tabs[1].root, 2));
        // A non-crossing drag leaves the active index untouched.
        let mut tree = three_tabs();
        tree.active_tab = 2; // "c"
        assert!(move_tab(&mut tree, 0, 1)); // [b, a, c]
        assert_eq!(tree.active_tab, 2);
    }
}
