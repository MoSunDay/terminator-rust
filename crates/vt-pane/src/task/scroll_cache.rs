//! Bounded direct-mapped scrollback row cache keyed by absolute line index.
//!
//! When the user scrolls up/down through scrollback without new PTY output,
//! resize, theme change, or active selection, previously seen rows are served
//! in O(1) (`Arc::clone` on [`RowCells`]) — completely bypassing libghostty's
//! `render_state.update()` and per-row FFI traversal.

use crate::term::{fold_frame_bg_hash, Frame, FrameCursor, RowCells};

/// Power-of-two direct-mapped slot count: zero collisions across any 256-line
/// scroll window, O(1) lookup/insert, and zero heap usage until first scroll.
const SLOTS: usize = 256;
const MASK: usize = SLOTS - 1;

#[derive(Clone)]
struct CachedRow {
    abs_y: u64,
    cells: RowCells,
    row_hash: u64,
    bg_hash: u64,
    has_blink: bool,
    wrapped: bool,
    wrap_cont: bool,
    has_hyperlink: bool,
}

/// Plain-data scrollback row cache embedded in [`super::Session`].
#[derive(Default)]
pub(crate) struct ScrollCache {
    slots: Vec<Option<CachedRow>>,
    pub(crate) viewport_offset: Option<u64>,
    pub(crate) total_lines: u64,
    pub(crate) viewport_len: u64,
    pub(crate) live_cursor: Option<FrameCursor>,
    /// True when `sess.cache` was satisfied directly from `ScrollCache`
    /// without calling `render_state.update()`. Forces a full rebuild on the
    /// next content arrival so partial dirty tracking never reads stale rows.
    pub(crate) render_state_desynced: bool,
}

/// Drop all cached scrollback rows and viewport tracking.
pub(crate) fn clear(sc: &mut ScrollCache) {
    if !sc.slots.is_empty() {
        sc.slots.fill(None);
    }
    sc.viewport_offset = None;
    sc.total_lines = 0;
    sc.viewport_len = 0;
    sc.live_cursor = None;
    sc.render_state_desynced = false;
}

/// Record a range of rows from `frame` before they rotate out of the viewport.
pub(crate) fn deposit_range(
    sc: &mut ScrollCache,
    frame: &Frame,
    start_vy: usize,
    count: usize,
    abs_base: u64,
) {
    if count == 0 {
        return;
    }
    if sc.slots.is_empty() {
        sc.slots = vec![None; SLOTS];
    }
    for i in 0..count {
        let vy = start_vy + i;
        let abs_y = abs_base + vy as u64;
        let has_blink = frame.has_blink && frame.cells[vy].iter().any(|c| c.blink);
        let entry = CachedRow {
            abs_y,
            cells: frame.cells[vy].clone(),
            row_hash: frame.row_hashes[vy],
            bg_hash: frame.bg_hashes[vy],
            has_blink,
            wrapped: frame.row_wrapped.get(vy).copied().unwrap_or(false),
            wrap_cont: frame.row_wrap_cont.get(vy).copied().unwrap_or(false),
            has_hyperlink: frame.row_has_hyperlink.get(vy).copied().unwrap_or(false),
        };
        sc.slots[(abs_y as usize) & MASK] = Some(entry);
    }
}

/// Try to fill `start_vy..start_vy + count` in `frame` from cached absolute
/// scrollback lines `abs_after + start_vy..`. Returns `true` iff ALL `count`
/// rows hit AND the cursor for `abs_after` is known.
pub(crate) fn try_fill_exposed(
    sc: &mut ScrollCache,
    frame: &mut Frame,
    start_vy: usize,
    count: usize,
    abs_after: u64,
    total: u64,
    len: u64,
) -> bool {
    if sc.slots.is_empty() || count == 0 {
        return false;
    }
    let at_bottom = abs_after.saturating_add(len) >= total;
    if at_bottom && sc.live_cursor.is_none() {
        return false;
    }
    for i in 0..count {
        let abs_y = abs_after + (start_vy + i) as u64;
        let Some(entry) = sc.slots[(abs_y as usize) & MASK].as_ref() else {
            return false;
        };
        if entry.abs_y != abs_y || entry.cells.len() != usize::from(frame.cols) {
            return false;
        }
    }
    let mut added_blink = false;
    for i in 0..count {
        let vy = start_vy + i;
        let abs_y = abs_after + vy as u64;
        if let Some(entry) = sc.slots[(abs_y as usize) & MASK].as_ref() {
            frame.cells[vy] = entry.cells.clone();
            frame.row_has_selection[vy] = false;
            frame.row_hashes[vy] = entry.row_hash;
            frame.bg_hashes[vy] = entry.bg_hash;
            if let Some(w) = frame.row_wrapped.get_mut(vy) {
                *w = entry.wrapped;
            }
            if let Some(wc) = frame.row_wrap_cont.get_mut(vy) {
                *wc = entry.wrap_cont;
            }
            if let Some(hl) = frame.row_has_hyperlink.get_mut(vy) {
                *hl = entry.has_hyperlink;
            }
            added_blink |= entry.has_blink;
        }
    }
    fold_frame_bg_hash(frame);
    if added_blink {
        frame.has_blink = true;
    } else if frame.has_blink {
        frame.has_blink = frame.cells.iter().flatten().any(|c| c.blink);
    }
    if at_bottom {
        if let Some(cur) = sc.live_cursor {
            frame.cursor = cur;
        }
    } else {
        frame.cursor.visible = false;
    }
    sc.viewport_offset = Some(abs_after);
    sc.total_lines = total;
    sc.viewport_len = len;
    sc.render_state_desynced = true;
    true
}
