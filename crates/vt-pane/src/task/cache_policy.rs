//! Frame-cache invalidation policy for [`Session`](super::Session):
//! what may rebuild lazily, what must rebuild fully, and when a
//! bounded row span (selection edits) is allowed to scope the rebuild.
//!
//! The engine's own dirty tracking is the patch basis for content, but
//! `set_selection` flips it to FULL wholesale - so selection scoping
//! runs on session-side bookkeeping (`content_epoch` freshness) and
//! deliberately ignores the engine layers while a fresh span is
//! pending. See `mouse::select_drag` for the producer side.

use anyhow::Result;

use super::scroll_cache;
use super::Session;
use crate::term::{snapshot_frame_into, Frame};
/// The render snapshot, cached: rebuilt only after something visibly
/// changed (pty bytes via [`pump`], [`resize`], selection/viewport edits
/// or a theme sync invalidating via [`invalidate_frame`]). Rendering
/// paths use this; `frame` stays the uncached fresh snapshot.
///
/// PERF: when only PTY output invalidated the cache, the rebuild goes
/// through the engine's dirty-row tracking and patches just the rows that
/// changed (a 10k-cell pane then costs a few hundred FFI calls instead of
/// ~50k), reusing the cached grid's cells and strings in place.
pub fn frame_cached(sess: &mut Session) -> &Frame {
    if !sess.cache_valid {
        let full = sess.cache_full;
        // Only a span with no content arrival behind it may bypass the
        // engine's dirty state; a stale one would hide real changes.
        let pending = match (sess.pending_rows, sess.content_epoch) {
            (Some((span, epoch)), now) if epoch == now => Some(span),
            _ => None,
        };
        let built = snapshot_frame_into(
            &mut sess.term,
            &mut sess.render_state,
            &mut sess.row_it,
            &mut sess.cell_it,
            &mut sess.cache,
            full,
            pending,
        );
        bank_snapshot(sess, built);
    }
    &sess.cache
}

/// Bank a `snapshot_frame_into` outcome into the cache policy: success
/// publishes the frame, failure keeps the cache invalid for a FULL rebuild.
pub(crate) fn bank_snapshot(sess: &mut Session, built: Result<()>) {
    match built {
        Ok(()) => {
            sess.cache_valid = true;
            sess.cache_full = false;
            // The rebuild consumed the row span alongside the engine's
            // own dirty layers; keeping it would re-invalidate forever.
            sess.pending_rows = None;
            // Every row flag was cleared while passing and the global
            // layer was consumed by the row iterator update.
            sess.engine_clean = true;
            sess.sel_dirt = false;
            sess.scroll_cache.render_state_desynced = false;
            // Sync the true rendered selection span so scrolling, resizes, and
            // multi-line soft-wrapped selections never leave ghost highlights
            // behind on a subsequent clear or drag.
            sess.sel_span = match (sess.sel_span, sess.cache.selection_span()) {
                (Some((sa, sb)), Some((a, b))) => Some((sa.min(a), sb.max(b))),
                (None, Some(span)) => Some(span),
                (_, None) => None,
            };
        }
        Err(e) => {
            log::warn!("frame snapshot: {e}");
            scroll_cache::clear(&mut sess.scroll_cache);
            // The frame may be half-updated: drop it AND keep the
            // cache invalid, so the next call rebuilds on the FULL
            // path (a "valid" cache would replay the half-built frame
            // forever - its generation never changes).
            sess.cache = Frame::default();
            sess.cache_valid = false;
            sess.cache_full = true;
        }
    }
}

/// Drop the cached snapshot and make the next rebuild re-read EVERY grid
/// row. Used whenever the change is invisible to the engine's per-row
/// dirty flags: selection edits, viewport scrolling, palette/theme swaps
/// and resizes.
pub fn invalidate_frame(sess: &mut Session) {
    scroll_cache::clear(&mut sess.scroll_cache);
    sess.cache_valid = false;
    sess.cache_full = true;
    sess.frame_gen += 1;
    sess.content_epoch += 1;
    // Content-class change (or unknown): the engine may hold real dirt
    // and any pending selection span is stale.
    sess.engine_clean = false;
    sess.sel_dirt = false;
    sess.sel_span = None;
    sess.sel_anchor = None;
}

/// Invalidate a bounded span of viewport rows for the next cached
/// rebuild (selection edits: the caller bounded which rows can have
/// changed, see `mouse::select_drag`). Bumps `frame_gen` - the pane bg
/// layer merges selection runs, so it rebuilds whole - but row patching
/// stays inside the span plus whatever the engine itself dirtied. A
/// pending FULL rebuild stays dominant.
pub fn invalidate_frame_rows_span(sess: &mut Session, y0: u32, y1: u32) {
    scroll_cache::clear(&mut sess.scroll_cache);
    invalidate_frame_rows_span_keep_scroll(sess, y0, y1);
}

fn invalidate_frame_rows_span_keep_scroll(sess: &mut Session, y0: u32, y1: u32) {
    sess.cache_valid = false;
    sess.frame_gen += 1;
    if sess.cache_full {
        return;
    }
    let span = (y0.min(y1), y0.max(y1));
    sess.pending_rows = Some(match sess.pending_rows {
        Some(((a, b), epoch)) => ((a.min(span.0), b.max(span.1)), epoch),
        None => (span, sess.content_epoch),
    });
}

/// Drop the cached snapshot after PTY output. The engine marks the rows
/// its content touched, so the rebuild patches only those (see
/// [`frame_cached`]); a pending full invalidation stays pending, because
/// row patching must never be trusted for a change it cannot see.
pub fn invalidate_frame_rows(sess: &mut Session) {
    let desynced = sess.scroll_cache.render_state_desynced;
    scroll_cache::clear(&mut sess.scroll_cache);
    sess.cache_valid = false;
    sess.frame_gen += 1;
    sess.content_epoch += 1;
    // If a row-scoped span (e.g. rotated scroll rows or a pending selection
    // edit) had not yet been rebuilt before real PTY output arrived, OR if
    // previous scrolls were served directly from `ScrollCache` without updating
    // `RenderState`, force a FULL rebuild so stale rows are never skipped.
    if sess.pending_rows.take().is_some() || desynced {
        sess.cache_full = true;
    }
    // Real content arrived: the engine holds genuine dirty rows and any
    // previously recorded selection rows may have scrolled.
    sess.engine_clean = false;
    sess.sel_dirt = false;
    sess.sel_span = None;
    sess.sel_anchor = None;
}

/// Rotate the cached viewport rows by `shift` (`< 0` = scrolled up into
/// history so rows move down and `0..k` are newly exposed; `> 0` = scrolled
/// down toward live so rows move up and `rows-k..rows` are newly exposed) and
/// invalidate ONLY the `|shift|` newly exposed rows instead of all `rows`.
/// Falls back to a full rebuild whenever the cache is not clean, a selection
/// is active/dragging, or `|shift| >= rows`.
pub fn invalidate_frame_scroll(sess: &mut Session, shift: i64) {
    invalidate_frame_scroll_at(sess, shift, None);
}

pub(crate) fn invalidate_frame_scroll_at(
    sess: &mut Session,
    shift: i64,
    geom: Option<(u64, u64, u64, u64)>,
) {
    if shift == 0 {
        return;
    }
    let rows = sess.cache.cells.len();
    let k = shift.unsigned_abs() as usize;
    if !sess.cache_valid
        || sess.cache_full
        || !(sess.engine_clean || sess.sel_dirt)
        || sess.sel_span.is_some()
        || sess.sel_anchor.is_some()
        || rows == 0
        || k >= rows
        || sess.cache.row_gens.len() != rows
        || sess.cache.row_has_selection.len() != rows
        || sess.cache.row_hashes.len() != rows
        || sess.cache.bg_hashes.len() != rows
    {
        invalidate_frame(sess);
        return;
    }
    if let Some((before, _after, total, len)) = geom {
        if rows == len as usize {
            if before.saturating_add(len) >= total {
                sess.scroll_cache.live_cursor = Some(sess.cache.cursor);
            }
            if shift < 0 {
                scroll_cache::deposit_range(
                    &mut sess.scroll_cache,
                    &sess.cache,
                    rows - k,
                    k,
                    before,
                );
            } else {
                scroll_cache::deposit_range(&mut sess.scroll_cache, &sess.cache, 0, k, before);
            }
        }
    }
    let span = if shift < 0 {
        sess.cache.cells.rotate_right(k);
        sess.cache.row_gens.rotate_right(k);
        sess.cache.row_has_selection.rotate_right(k);
        sess.cache.row_hashes.rotate_right(k);
        sess.cache.bg_hashes.rotate_right(k);
        if sess.cache.row_wrapped.len() == rows {
            sess.cache.row_wrapped.rotate_right(k);
            sess.cache.row_wrap_cont.rotate_right(k);
            sess.cache.row_has_hyperlink.rotate_right(k);
        }
        (0u32, (k - 1) as u32)
    } else {
        sess.cache.cells.rotate_left(k);
        sess.cache.row_gens.rotate_left(k);
        sess.cache.row_has_selection.rotate_left(k);
        sess.cache.row_hashes.rotate_left(k);
        sess.cache.bg_hashes.rotate_left(k);
        if sess.cache.row_wrapped.len() == rows {
            sess.cache.row_wrapped.rotate_left(k);
            sess.cache.row_wrap_cont.rotate_left(k);
            sess.cache.row_has_hyperlink.rotate_left(k);
        }
        ((rows - k) as u32, (rows - 1) as u32)
    };
    // Every moved row sits at a new viewport y: bump row_gens so render-side
    // caches never mistake a shifted row for an unmoved in-place hit, while
    // keeping its row_hash/bg_hash intact for scroll-reuse.
    for g in &mut sess.cache.row_gens {
        *g += 1;
    }
    if let Some((_before, after, total, len)) = geom {
        if rows == len as usize {
            let start_vy = span.0 as usize;
            if scroll_cache::try_fill_exposed(
                &mut sess.scroll_cache,
                &mut sess.cache,
                start_vy,
                k,
                after,
                total,
                len,
            ) {
                sess.frame_gen += 1;
                return;
            }
            sess.scroll_cache.viewport_offset = Some(after);
            sess.scroll_cache.total_lines = total;
            sess.scroll_cache.viewport_len = len;
            invalidate_frame_rows_span_keep_scroll(sess, span.0, span.1);
            return;
        }
    }
    invalidate_frame_rows_span(sess, span.0, span.1);
}

/// Current frame-cache generation: changes whenever something visibly
/// invalidated the snapshot, so render-side caches can key on it.
pub fn frame_gen(sess: &Session) -> u64 {
    sess.frame_gen
}
