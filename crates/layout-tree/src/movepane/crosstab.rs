//! Cross-tab pane migration: move a pane leaf between two tabs of the tree.

use super::surgery::{attach_next_to, swap_leaf_ids};
use super::DropZone;
use crate::tabs::{close_tab, remove_pane_node};
use crate::tree::{contains_pane, LayoutTree, Node, PaneId};

/// Zero-allocation fallback focus lookup matching `close_pane`: greatest pane
/// id strictly below `moved`, else smallest pane id in `node`.
fn fallback_focus(node: &Node, moved: PaneId) -> Option<PaneId> {
    fn walk(n: &Node, moved: PaneId, best_below: &mut Option<PaneId>, min: &mut Option<PaneId>) {
        match n {
            Node::Pane { id } => {
                let id = *id;
                if id < moved && best_below.is_none_or(|b| id > b) {
                    *best_below = Some(id);
                }
                if min.is_none_or(|m| id < m) {
                    *min = Some(id);
                }
            }
            Node::Split { first, second, .. } => {
                walk(first, moved, best_below, min);
                walk(second, moved, best_below, min);
            }
        }
    }
    let (mut best_below, mut min) = (None, None);
    walk(node, moved, &mut best_below, &mut min);
    best_below.or(min)
}

/// Move `pane` from tab `from_tab` to land next to `target` in `to_tab`:
/// an edge zone detaches the pane leaf and re-splits the target leaf —
/// the source tab keeps its remaining panes, or closes when the pane was
/// its last one; [`DropZone::Center`] swaps the two panes' slots across
/// the tabs (each pane takes the other's place). The moved pane lands
/// focused and the destination tab becomes active. Pure tree surgery —
/// sessions and pane meta are keyed by pane id and move with it.
/// Returns `false` (tree unchanged) when either tab index is out of
/// range, the tabs are the same (see [`move_pane_to_pane`]), or either
/// pane id is missing from its tab.
pub fn move_pane_across_tabs(
    tree: &mut LayoutTree,
    from_tab: usize,
    pane: PaneId,
    to_tab: usize,
    target: PaneId,
    zone: DropZone,
    ratio: f32,
) -> bool {
    if from_tab == to_tab
        || pane == target
        || from_tab >= tree.tabs.len()
        || to_tab >= tree.tabs.len()
        || !contains_pane(&tree.tabs[from_tab].root, pane)
        || !contains_pane(&tree.tabs[to_tab].root, target)
    {
        return false;
    }
    if zone == DropZone::Center {
        swap_leaf_ids(&mut tree.tabs[from_tab].root, pane, target);
        swap_leaf_ids(&mut tree.tabs[to_tab].root, target, pane);
        if tree.tabs[from_tab].focused == pane {
            tree.tabs[from_tab].focused = target;
        }
        tree.tabs[to_tab].focused = pane;
        tree.active_tab = to_tab;
        return true;
    }
    let old_root = std::mem::replace(&mut tree.tabs[from_tab].root, Node::Pane { id: pane });
    let to_idx = match remove_pane_node(old_root, pane) {
        Some(rest) => {
            if tree.tabs[from_tab].focused == pane {
                if let Some(id) = fallback_focus(&rest, pane) {
                    tree.tabs[from_tab].focused = id;
                }
            }
            tree.tabs[from_tab].root = rest;
            to_tab
        }
        // The pane was the source tab's last one: closing `from_tab` shifts
        // `to_tab` down by 1 iff `from_tab < to_tab`.
        None => {
            close_tab(tree, from_tab);
            if from_tab < to_tab {
                to_tab - 1
            } else {
                to_tab
            }
        }
    };
    if !attach_next_to(&mut tree.tabs[to_idx].root, target, pane, zone, ratio) {
        return false;
    }
    tree.tabs[to_idx].focused = pane;
    tree.active_tab = to_idx;
    true
}
