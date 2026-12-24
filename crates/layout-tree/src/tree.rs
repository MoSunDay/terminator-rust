//! The pane tree model: plain data plus free functions (no methods, no
//! traits). Tree/tab lifecycle operations live in [`crate::tabs`], geometry
//! in [`crate::layout`] and focus in [`crate::focus`].

use crate::rect::Axis;
use crate::tabs::alloc_pane_id;

/// Identifier of a terminal pane. Unique within a [`LayoutTree`]; ids start at 1.
pub type PaneId = u64;

/// Lower bound for a split ratio.
pub const MIN_RATIO: f32 = 0.05;
/// Upper bound for a split ratio.
pub const MAX_RATIO: f32 = 0.95;

/// Normalize a split ratio into `MIN_RATIO..=MAX_RATIO`, mapping non-finite
/// values (`NaN`, `±inf`) to `0.5` so split trees can never be poisoned.
pub fn clamp_ratio(ratio: f32) -> f32 {
    if ratio.is_finite() {
        ratio.clamp(MIN_RATIO, MAX_RATIO)
    } else {
        0.5
    }
}

/// A node of a tab's pane tree.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    /// A leaf: a single terminal pane.
    Pane {
        /// The pane's unique id.
        id: PaneId,
    },
    /// An inner node dividing its area between two subtrees with a divider.
    Split {
        /// Orientation of the divider (see [`crate::rect::Axis`]).
        axis: Axis,
        /// Fraction of the usable length given to `first`,
        /// always in `MIN_RATIO..=MAX_RATIO`.
        ratio: f32,
        /// First (top / left) child.
        first: Box<Node>,
        /// Second (bottom / right) child.
        second: Box<Node>,
    },
}

/// A tab: a title plus its pane tree and the focused pane.
#[derive(Debug, Clone)]
pub struct Tab {
    /// User-visible tab title.
    pub title: String,
    /// Root of the binary pane tree.
    pub root: Node,
    /// Pane currently focused in this tab.
    pub focused: PaneId,
}

/// Whole-layout state: all tabs, the active tab and the pane id allocator.
#[derive(Debug, Clone)]
pub struct LayoutTree {
    /// All tabs, in display order.
    pub tabs: Vec<Tab>,
    /// Index of the active tab (kept valid by the tab operations).
    pub active_tab: usize,
    /// Next pane id handed out by [`crate::tabs::alloc_pane_id`].
    pub(crate) next_pane_id: PaneId,
}

/// Number of panes (leaves) in `node`.
pub fn pane_count(node: &Node) -> usize {
    match node {
        Node::Pane { .. } => 1,
        Node::Split { first, second, .. } => pane_count(first) + pane_count(second),
    }
}

/// Collects the pane ids of `node` in tree order (first subtree first).
pub fn pane_ids(node: &Node, out: &mut Vec<PaneId>) {
    match node {
        Node::Pane { id } => out.push(*id),
        Node::Split { first, second, .. } => {
            pane_ids(first, out);
            pane_ids(second, out);
        }
    }
}

/// The pane ids of `node`, sorted ascending.
pub fn sorted_pane_ids(node: &Node) -> Vec<PaneId> {
    let mut ids = Vec::new();
    pane_ids(node, &mut ids);
    ids.sort_unstable();
    ids
}

/// Smallest pane id in the subtree (None only for an impossible empty tree).
pub fn min_pane_id(node: &Node) -> Option<PaneId> {
    match node {
        Node::Pane { id } => Some(*id),
        Node::Split { first, second, .. } => match (min_pane_id(first), min_pane_id(second)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, b) => b,
        },
    }
}

/// True when any leaf pane id satisfies `pred` (early-exit, no allocation).
pub fn any_pane_id(node: &Node, pred: impl Fn(PaneId) -> bool) -> bool {
    any_pane_with(node, &pred)
}

/// Recursive worker of [`any_pane_id`]: a trait object keeps the
/// instantiation shallow while still short-circuiting per subtree.
fn any_pane_with(node: &Node, pred: &dyn Fn(PaneId) -> bool) -> bool {
    match node {
        Node::Pane { id } => pred(*id),
        Node::Split { first, second, .. } => {
            any_pane_with(first, pred) || any_pane_with(second, pred)
        }
    }
}

/// First node in tree order whose pane id is `pane`.
pub fn find_node(node: &Node, pane: PaneId) -> Option<&Node> {
    match node {
        Node::Pane { id } if *id == pane => Some(node),
        Node::Pane { .. } => None,
        Node::Split { first, second, .. } => {
            find_node(first, pane).or_else(|| find_node(second, pane))
        }
    }
}

/// Mutable variant of [`find_node`].
pub fn find_node_mut(node: &mut Node, pane: PaneId) -> Option<&mut Node> {
    match node {
        Node::Pane { id } if *id == pane => Some(node),
        Node::Pane { .. } => None,
        Node::Split { first, second, .. } => {
            find_node_mut(first, pane).or_else(|| find_node_mut(second, pane))
        }
    }
}

/// True when `node` contains a pane with id `pane`.
pub fn contains_pane(node: &Node, pane: PaneId) -> bool {
    find_node(node, pane).is_some()
}

/// Replaces the pane `pane` of tab `tab` with `Split { axis, 0.5, old, new }`
/// and focuses the new pane. Returns its id, or `None` (unchanged tree, no id
/// consumed) when the tab or pane does not exist.
pub fn split_pane(tree: &mut LayoutTree, tab: usize, pane: PaneId, axis: Axis) -> Option<PaneId> {
    split_pane_ratio(tree, tab, pane, axis, 0.5)
}

/// Like [`split_pane`] but the new pane's share of the split is `ratio`,
/// clamped to `MIN_RATIO..=MAX_RATIO` (non-finite falls back to 0.5).
pub fn split_pane_ratio(
    tree: &mut LayoutTree,
    tab: usize,
    pane: PaneId,
    axis: Axis,
    ratio: f32,
) -> Option<PaneId> {
    let ratio = clamp_ratio(ratio);
    if !contains_pane(&tree.tabs.get(tab)?.root, pane) {
        return None;
    }
    let new_id = alloc_pane_id(tree);
    let t = tree.tabs.get_mut(tab)?;
    let target = find_node_mut(&mut t.root, pane)?;
    let old = std::mem::replace(target, Node::Pane { id: new_id });
    *target = Node::Split {
        axis,
        ratio,
        first: Box::new(old),
        second: Box::new(Node::Pane { id: new_id }),
    };
    t.focused = new_id;
    Some(new_id)
}

/// Single-pass O(N) DFS helper for [`parent_axis`]: returns `(found, axis)`.
fn parent_axis_rec(node: &Node, pane: PaneId) -> (bool, Option<Axis>) {
    match node {
        Node::Pane { id } => (*id == pane, None),
        Node::Split {
            axis,
            first,
            second,
            ..
        } => {
            let (found, inner) = parent_axis_rec(first, pane);
            if found {
                return (true, inner.or(Some(*axis)));
            }
            let (found, inner) = parent_axis_rec(second, pane);
            if found {
                return (true, inner.or(Some(*axis)));
            }
            (false, None)
        }
    }
}

/// Axis of the innermost split containing `pane` (its direct parent).
/// `None` when `pane` is the root pane or absent from the tree.
pub fn parent_axis(node: &Node, pane: PaneId) -> Option<Axis> {
    parent_axis_rec(node, pane).1
}

/// Single-pass O(N) DFS helper for [`parent_ratio`]: returns `(found, ratio)`.
fn parent_ratio_rec(node: &Node, pane: PaneId) -> (bool, Option<f32>) {
    match node {
        Node::Pane { id } => (*id == pane, None),
        Node::Split {
            ratio,
            first,
            second,
            ..
        } => {
            let (found, inner) = parent_ratio_rec(first, pane);
            if found {
                return (true, inner.or(Some(*ratio)));
            }
            let (found, inner) = parent_ratio_rec(second, pane);
            if found {
                return (true, inner.or(Some(*ratio)));
            }
            (false, None)
        }
    }
}

/// Current ratio of the innermost split containing `pane` (see
/// [`parent_axis`] for the `None` cases).
pub fn parent_ratio(node: &Node, pane: PaneId) -> Option<f32> {
    parent_ratio_rec(node, pane).1
}

/// Single-pass O(N) DFS helper for [`set_parent_ratio`]: returns `(found, updated)`.
fn set_parent_ratio_rec(node: &mut Node, pane: PaneId, clamped: f32) -> (bool, bool) {
    match node {
        Node::Pane { id } => (*id == pane, false),
        Node::Split {
            ratio: node_ratio,
            first,
            second,
            ..
        } => {
            let (found, updated) = set_parent_ratio_rec(first, pane, clamped);
            if found {
                if !updated {
                    *node_ratio = clamped;
                }
                return (true, true);
            }
            let (found, updated) = set_parent_ratio_rec(second, pane, clamped);
            if found {
                if !updated {
                    *node_ratio = clamped;
                }
                return (true, true);
            }
            (false, false)
        }
    }
}

/// Sets the ratio of the innermost split containing `pane` (its direct
/// parent), clamped to `MIN_RATIO..=MAX_RATIO` (non-finite falls back to 0.5).
/// Returns whether a parent split was found and updated.
pub fn set_parent_ratio(node: &mut Node, pane: PaneId, ratio: f32) -> bool {
    let clamped = clamp_ratio(ratio);
    set_parent_ratio_rec(node, pane, clamped).1
}

/// Single-pass O(N) DFS helper for [`set_ratio_at_level`]: returns `(found, updated)`.
fn set_ratio_at_level_rec(
    node: &mut Node,
    pane: PaneId,
    level: usize,
    clamped: f32,
) -> (bool, bool) {
    match node {
        Node::Pane { id } => (*id == pane, false),
        Node::Split {
            ratio: node_ratio,
            first,
            second,
            ..
        } => {
            if level == 0 {
                if contains_pane(first, pane) || contains_pane(second, pane) {
                    *node_ratio = clamped;
                    return (true, true);
                }
                return (false, false);
            }
            let (found, updated) = set_ratio_at_level_rec(first, pane, level - 1, clamped);
            if found {
                return (true, updated);
            }
            set_ratio_at_level_rec(second, pane, level - 1, clamped)
        }
    }
}

/// Set the ratio of the `level`-th split along the path from the root
/// down to `pane`: level 0 is the outermost split containing `pane`,
/// level 1 the next one down, and so on. Returns false when `pane` is
/// missing or the path has no split at that level.
pub fn set_ratio_at_level(node: &mut Node, pane: PaneId, level: usize, ratio: f32) -> bool {
    let clamped = clamp_ratio(ratio);
    set_ratio_at_level_rec(node, pane, level, clamped).1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tabs::{new_tree, next_pane_id};

    fn pane(id: PaneId) -> Node {
        Node::Pane { id }
    }

    /// Root split horizontally (pane 1 top, pane 2 bottom), then pane 1
    /// split vertically (pane 1 left, pane 3 right).
    fn three_panes() -> LayoutTree {
        let mut tree = new_tree("main");
        assert_eq!(split_pane(&mut tree, 0, 1, Axis::Horizontal), Some(2));
        assert_eq!(split_pane(&mut tree, 0, 1, Axis::Vertical), Some(3));
        tree
    }

    #[test]
    fn split_builds_expected_structure() {
        let tree = three_panes();
        let expected = Node::Split {
            axis: Axis::Horizontal,
            ratio: 0.5,
            first: Box::new(Node::Split {
                axis: Axis::Vertical,
                ratio: 0.5,
                first: Box::new(pane(1)),
                second: Box::new(pane(3)),
            }),
            second: Box::new(pane(2)),
        };
        assert_eq!(tree.tabs[0].root, expected);
        assert_eq!(tree.tabs[0].focused, 3); // newest pane is focused
        assert_eq!(next_pane_id(&tree), 4);
    }

    #[test]
    fn pane_count_and_ids() {
        let tree = three_panes();
        let root = &tree.tabs[0].root;
        assert_eq!(pane_count(root), 3);
        let mut ids = Vec::new();
        pane_ids(root, &mut ids);
        assert_eq!(ids, vec![1, 3, 2]); // tree order
        assert_eq!(sorted_pane_ids(root), vec![1, 2, 3]);
    }

    #[test]
    fn min_pane_id_matches_first_sorted_id() {
        let tree = three_panes();
        let root = &tree.tabs[0].root;
        assert_eq!(min_pane_id(root), sorted_pane_ids(root).first().copied());
        assert_eq!(min_pane_id(root), Some(1));
        // A split whose left subtree holds the larger ids: min still wins.
        let swapped = Node::Split {
            axis: Axis::Vertical,
            ratio: 0.5,
            first: Box::new(pane(9)),
            second: Box::new(Node::Split {
                axis: Axis::Horizontal,
                ratio: 0.5,
                first: Box::new(pane(7)),
                second: Box::new(pane(2)),
            }),
        };
        assert_eq!(min_pane_id(&swapped), Some(2));
    }

    #[test]
    fn min_pane_id_of_single_pane() {
        assert_eq!(min_pane_id(&pane(42)), Some(42));
    }

    #[test]
    fn any_pane_id_matches_and_short_circuits() {
        let tree = three_panes();
        let root = &tree.tabs[0].root;
        assert!(any_pane_id(root, |id| id == 1));
        assert!(any_pane_id(root, |id| id == 2));
        assert!(any_pane_id(root, |id| id == 3));
        assert!(!any_pane_id(root, |id| id == 4));
        assert!(any_pane_id(root, |id| id > 2));
        assert!(!any_pane_id(root, |_| false));
        // Early exit: stop at the first match instead of visiting everything.
        // (Cell keeps the closure `Fn`; the public signature takes `impl Fn`.)
        let seen = std::cell::Cell::new(0u32);
        let hit = any_pane_id(root, |id| {
            seen.set(seen.get() + 1);
            id == 1
        });
        assert!(hit);
        assert_eq!(seen.get(), 1); // first leaf matches, the rest never visited
    }

    #[test]
    fn find_and_contains() {
        let tree = three_panes();
        let root = &tree.tabs[0].root;
        assert_eq!(find_node(root, 2), Some(&pane(2)));
        assert_eq!(find_node(root, 3), Some(&pane(3)));
        assert_eq!(find_node(root, 99), None);
        assert!(contains_pane(root, 1));
        assert!(!contains_pane(root, 42));
        let mut root = tree.tabs[0].root.clone();
        let found = find_node_mut(&mut root, 1);
        assert!(matches!(found, Some(Node::Pane { id: 1 })));
        assert!(find_node_mut(&mut root, 9).is_none());
    }

    #[test]
    fn split_missing_pane_consumes_no_id() {
        let mut tree = three_panes();
        assert_eq!(split_pane(&mut tree, 0, 99, Axis::Horizontal), None);
        assert_eq!(split_pane(&mut tree, 7, 1, Axis::Horizontal), None);
        assert_eq!(next_pane_id(&tree), 4); // nothing allocated
        assert_eq!(pane_count(&tree.tabs[0].root), 3);
    }

    #[test]
    fn ratio_targets_innermost_parent() {
        let mut tree = three_panes();
        let root = &mut tree.tabs[0].root;
        assert!(set_parent_ratio(root, 1, 0.7));
        assert_eq!(parent_ratio(root, 1), Some(0.7)); // vertical split changed
        assert_eq!(parent_axis(root, 1), Some(Axis::Vertical));
        assert_eq!(parent_ratio(root, 2), Some(0.5)); // untouched
        assert_eq!(parent_axis(root, 2), Some(Axis::Horizontal));
    }

    #[test]
    fn ratio_is_clamped() {
        let mut tree = three_panes();
        let root = &mut tree.tabs[0].root;
        assert!(set_parent_ratio(root, 1, 0.0));
        assert_eq!(parent_ratio(root, 1), Some(MIN_RATIO));
        assert!(set_parent_ratio(root, 1, 2.0));
        assert_eq!(parent_ratio(root, 1), Some(MAX_RATIO));
    }

    #[test]
    fn ratio_of_missing_or_root_pane_fails() {
        let mut tree = three_panes();
        assert!(!set_parent_ratio(&mut tree.tabs[0].root, 99, 0.5));
        let mut single = new_tree("solo");
        assert_eq!(parent_axis(&single.tabs[0].root, 1), None);
        assert_eq!(parent_ratio(&single.tabs[0].root, 1), None);
        assert!(!set_parent_ratio(&mut single.tabs[0].root, 1, 0.5));
    }

    #[test]
    fn set_ratio_at_level_zero_targets_root_split() {
        let mut tree = three_panes();
        let root = &mut tree.tabs[0].root;
        assert!(set_ratio_at_level(root, 1, 0, 0.8));
        // pane 2 hangs directly off the root split: its parent ratio is
        // the root horizontal ratio.
        assert_eq!(parent_ratio(root, 2), Some(0.8));
        // The inner vertical split around pane 1 is untouched.
        assert_eq!(parent_ratio(root, 1), Some(0.5));
    }

    #[test]
    fn set_ratio_at_level_one_targets_inner_split() {
        let mut tree = three_panes();
        let root = &mut tree.tabs[0].root;
        assert!(set_ratio_at_level(root, 1, 1, 0.3));
        assert_eq!(parent_ratio(root, 1), Some(0.3)); // inner vertical split
        assert_eq!(parent_ratio(root, 2), Some(0.5)); // root stays 0.5
    }

    #[test]
    fn set_ratio_at_level_beyond_path_fails() {
        let mut tree = three_panes();
        let root = &mut tree.tabs[0].root;
        // pane 2's path only has one split: level 1 does not exist.
        assert!(!set_ratio_at_level(root, 2, 1, 0.9));
        assert_eq!(parent_ratio(root, 1), Some(0.5));
        assert_eq!(parent_ratio(root, 2), Some(0.5));
        // Missing pane: false and unchanged.
        assert!(!set_ratio_at_level(root, 99, 0, 0.5));
        assert_eq!(parent_ratio(root, 2), Some(0.5));
    }

    #[test]
    fn split_ratio_clamps_to_bounds() {
        let mut tree = new_tree("main");
        assert!(split_pane_ratio(&mut tree, 0, 1, Axis::Vertical, 0.0).is_some());
        let root = &tree.tabs[0].root;
        assert_eq!(parent_ratio(root, 2), Some(MIN_RATIO));
        assert!(split_pane_ratio(&mut tree, 0, 2, Axis::Vertical, 2.0).is_some());
        let root = &tree.tabs[0].root;
        assert_eq!(parent_ratio(root, 2), Some(MAX_RATIO));
        assert!(split_pane_ratio(&mut tree, 0, 2, Axis::Vertical, f32::NAN).is_some());
        let root = &tree.tabs[0].root;
        assert_eq!(parent_ratio(root, 2), Some(0.5));
    }

    #[test]
    fn non_finite_ratios_never_poison_split_nodes() {
        let mut tree = three_panes();
        let root = &mut tree.tabs[0].root;
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(set_parent_ratio(root, 1, bad));
            assert_eq!(parent_ratio(root, 1), Some(0.5));
            assert!(set_ratio_at_level(root, 1, 0, bad));
            assert_eq!(parent_ratio(root, 2), Some(0.5));
        }
    }
}
