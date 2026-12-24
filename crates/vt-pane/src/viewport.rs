//! Local viewport (scrollback review) actions and geometry.
//!
//! Thin pure helpers over [`Session`]: the callers (keyboard review keys,
//! the scrollbar indicator) stay free of libghostty-vt types.

use libghostty_vt::terminal::ScrollViewport;

use crate::Session;

/// Signed viewport delta for one page-step of `rows` visible rows (one
/// overlapping context line between consecutive pages).
///
/// A page is `rows - 1` lines so consecutive pages keep one line of
/// context; tiny viewports (rows < 2) still step a single line so the
/// key never becomes a no-op.
pub fn page_delta(rows: u16, up: bool) -> isize {
    let page = (u32::from(rows.max(2)) as isize - 1).max(1);
    if up {
        -page
    } else {
        page
    }
}

/// Scroll the viewport by signed `lines` (up = negative); the engine clamps.
/// Rotates cached rows and serves previously visited scrollback lines from
/// `ScrollCache` without calling `render_state.update()`.
pub fn scroll_by(sess: &mut Session, lines: isize) {
    if lines == 0 {
        return;
    }
    let tracked = sess
        .cache_valid
        .then_some(sess.scroll_cache.viewport_offset)
        .flatten();
    let before_geom = if let Some(off) = tracked {
        Some((
            off,
            sess.scroll_cache.total_lines,
            sess.scroll_cache.viewport_len,
        ))
    } else {
        sess.term
            .scrollbar()
            .ok()
            .map(|s| (s.offset, s.total, s.len))
    };
    sess.term.scroll_viewport(ScrollViewport::Delta(lines));
    let after = sess.term.scrollbar().ok();
    match (before_geom, after) {
        (Some((b, bt, bl)), Some(a)) if tracked.is_some() && (bt != a.total || bl != a.len) => {
            // Terminal grew/shrank behind the cache (e.g. direct vt_write in tests).
            let _ = b;
            crate::task::invalidate_frame(sess);
        }
        (Some((b, _, _)), Some(a)) if b == a.offset => {}
        (Some((b, _, _)), Some(a)) => {
            let shift = (a.offset as i64) - (b as i64);
            crate::task::invalidate_frame_scroll_at(
                sess,
                shift,
                Some((b, a.offset, a.total, a.len)),
            );
        }
        _ => crate::task::invalidate_frame(sess),
    }
}

/// Jump to the top of the scrollback history.
pub fn scroll_top(sess: &mut Session) {
    sess.term.scroll_viewport(ScrollViewport::Top);
    crate::task::invalidate_frame(sess);
}

/// Return to the live area (what follow_output does after typing).
pub fn scroll_bottom(sess: &mut Session) {
    sess.term.scroll_viewport(ScrollViewport::Bottom);
    crate::task::invalidate_frame(sess);
}

/// Viewport pinned to the live area (false = user scrolled into history).
pub fn pinned(sess: &Session) -> bool {
    sess.term.viewport_active().unwrap_or(true)
}

/// Scrollbar geometry `(offset, total, len)` in rows, for indicators.
pub fn geometry(sess: &Session) -> Option<(u64, u64, u64)> {
    sess.term
        .scrollbar()
        .ok()
        .map(|s| (s.offset, s.total, s.len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_steps_overlap_by_one_line() {
        assert_eq!(page_delta(24, true), -23);
        assert_eq!(page_delta(24, false), 23);
        assert_eq!(page_delta(2, true), -1);
        assert_eq!(page_delta(2, false), 1);
    }

    #[test]
    fn tiny_viewports_still_step_one_line() {
        // rows < 2 would otherwise compute a 0-line page (a stuck key).
        assert_eq!(page_delta(1, true), -1);
        assert_eq!(page_delta(1, false), 1);
        assert_eq!(page_delta(0, false), 1);
    }
}
