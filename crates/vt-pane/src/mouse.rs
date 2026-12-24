//! Mouse reporting, wheel translation and text selection for a session.
//!
//! Pure functions over [`Session`]: encode pointer events with the ghostty
//! mouse encoder (modes auto-synced from the terminal), route the wheel the
//! way desktop terminals do (app reporting -> alternate-screen arrow keys ->
//! viewport scrollback) and drive the ghostty selection gesture machine
//! (click / double-click word / triple-click line / drag / rectangle).

use std::time::{Duration, Instant};

use anyhow::Result;
use libghostty_vt::fmt::{Format, Formatter, FormatterOptions};
use libghostty_vt::key::{Key as GKey, Mods as GMods};
use libghostty_vt::mouse::{self, EncoderSize};
use libghostty_vt::screen::Screen;
use libghostty_vt::selection::gesture::{DragEvent, Geometry, Gesture, PressEvent, ReleaseEvent};
use libghostty_vt::terminal::{Mode, Point, PointCoordinate, ScrollViewport};

use crate::task as vtask;
use crate::Session;

/// Multi-click window for double/triple clicks (desktop-terminal default).
const REPEAT_INTERVAL: Duration = Duration::from_millis(500);
/// Lines per wheel step for arrows/scrollback (GNOME Terminal default).
pub const WHEEL_STEP_LINES: usize = 3;

/// Reusable encoder/gesture objects owned by each session (plain data;
/// functions below take it via `&mut Session`).
pub struct PointerState {
    encoder: mouse::Encoder<'static>,
    event: mouse::Event<'static>,
    gesture: Gesture<'static>,
    press: PressEvent<'static>,
    drag: DragEvent<'static>,
    release: ReleaseEvent<'static>,
    t0: Instant,
    /// Bitset of the mouse DEC modes (tracking kind + output format) the
    /// encoder options derive from; the C setopt clears per-cell motion
    /// dedup, so only refresh when the snapshot changes.
    last_modes: Option<u16>,
    /// Cached encoder size (setopt also clears motion-dedup state).
    last_size: Option<(u32, u32, u32, u32)>,
    /// Cached `any_button_pressed` flag to avoid redundant encoder FFI calls.
    last_any_button: Option<bool>,
    /// Pure-Rust intra-cell motion dedup state `(cell_x, cell_y, button, mods, any_button)`
    /// for cell-coordinate motion modes (1002/1003 without SGR-pixels 1016).
    last_motion: Option<(u16, u16, Option<mouse::Button>, GMods, bool)>,
    /// Reusable output scratch buffer (0 heap allocs per pointer/wheel event).
    encode_buf: Vec<u8>,
}

pub fn new_pointer_state() -> Result<PointerState> {
    let mut encoder = mouse::Encoder::new()?;
    encoder.set_track_last_cell(true);
    let mut press = PressEvent::new()?;
    press.set_repeat_interval(REPEAT_INTERVAL)?;
    Ok(PointerState {
        encoder,
        event: mouse::Event::new()?,
        gesture: Gesture::new()?,
        press,
        drag: DragEvent::new()?,
        release: ReleaseEvent::new()?,
        t0: Instant::now(),
        last_modes: None,
        last_size: None,
        last_any_button: None,
        last_motion: None,
        encode_buf: Vec::with_capacity(64),
    })
}

/// Any mouse tracking mode (9/1000/1002/1003) requested by the child.
pub fn is_mouse_tracking(sess: &Session) -> bool {
    sess.term.is_mouse_tracking().unwrap_or(false)
}

/// All DEC modes `set_options_from_terminal` derives encoder options
/// from — tracking kind (9/1000/1002/1003) and output format
/// (1005/1006/1015/1016) — packed into a bitset for cache comparison.
fn mouse_mode_bits(sess: &Session) -> u16 {
    if !sess.term.is_mouse_tracking().unwrap_or(false) {
        return 0;
    }
    const MODES: [Mode; 8] = [
        Mode::X10_MOUSE,
        Mode::NORMAL_MOUSE,
        Mode::BUTTON_MOUSE,
        Mode::ANY_MOUSE,
        Mode::UTF8_MOUSE,
        Mode::SGR_MOUSE,
        Mode::URXVT_MOUSE,
        Mode::SGR_PIXELS_MOUSE,
    ];
    let mut bits = 0u16;
    for (i, m) in MODES.iter().enumerate() {
        if sess.term.mode(*m).unwrap_or(false) {
            bits |= 1 << i;
        }
    }
    bits
}

/// Alternate screen active (vim/less/htop full-screen mode).
pub fn alt_screen(sess: &Session) -> bool {
    matches!(sess.term.active_screen(), Ok(Screen::Alternate))
}

/// What a wheel event should do (pure; unit-tested).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WheelRoute {
    /// Forward as button 4/5 reports to the child.
    Report,
    /// Send arrow keys (alternate screen, no tracking; VTE-style default).
    Arrows,
    /// Scroll the local viewport through scrollback.
    Viewport,
}

pub fn wheel_route(tracking: bool, shift: bool, alt: bool) -> WheelRoute {
    if tracking && !shift {
        WheelRoute::Report
    } else if alt && !shift {
        WheelRoute::Arrows
    } else {
        WheelRoute::Viewport
    }
}

/// Per-event wheel notch cap (prevents infinite/huge f32 deltas from stalling
/// the UI thread or overflowing step multiplication).
const MAX_WHEEL_NOTCHES: f32 = 100.0;

fn wheel_notches(lines: f32) -> Option<usize> {
    if !lines.is_finite() || lines.abs() < f32::EPSILON {
        return None;
    }
    Some(lines.abs().round().clamp(1.0, MAX_WHEEL_NOTCHES) as usize)
}

/// Arrow key and repeat count for a wheel delta in lines (up = positive).
pub fn wheel_arrows(lines: f32) -> Option<(GKey, usize)> {
    let notches = wheel_notches(lines)?;
    let key = if lines > 0.0 {
        GKey::ArrowUp
    } else {
        GKey::ArrowDown
    };
    Some((key, notches.saturating_mul(WHEEL_STEP_LINES)))
}

/// Viewport scroll delta for a wheel delta in lines (up = negative).
pub fn wheel_delta(lines: f32) -> Option<isize> {
    let notches = wheel_notches(lines)? as isize;
    let delta = notches.saturating_mul(WHEEL_STEP_LINES as isize);
    Some(if lines > 0.0 { -delta } else { delta })
}

/// Clamp surface-space pointer pixels into the terminal grid.
fn viewport_point(sess: &Session, x: f32, y: f32) -> Point {
    let (cw, ch) = vtask::cell_px(sess);
    // .max(1): a 0-sized grid would make clamp's min > max and panic;
    // subtract 1 so the clamped coordinate is always a valid in-bounds cell.
    let max_col = f32::from(sess.term.cols().unwrap_or(80).saturating_sub(1));
    let max_row = f32::from(sess.term.rows().unwrap_or(24).saturating_sub(1));
    Point::Viewport(PointCoordinate {
        x: (x / cw.max(1) as f32).clamp(0.0, max_col) as u16,
        y: (y / ch.max(1) as f32).clamp(0.0, max_row) as u32,
    })
}

/// Clamp surface pixels to the actual grid extent (the pane rect can be
/// taller/wider than whole cells; the trailing sliver is dead space).
fn clamp_grid_px(sess: &Session, x: f32, y: f32) -> (f32, f32) {
    let (cw, ch) = vtask::cell_px(sess);
    let (cw, ch) = (cw.max(1) as f32, ch.max(1) as f32);
    // .max(1.0) mirrors `viewport_point`: a 0-sized grid would make
    // clamp's min > max and panic; guard here so the invariant does not
    // depend on distant resizers.
    let cols = f32::from(sess.term.cols().unwrap_or(80)).max(1.0);
    let rows = f32::from(sess.term.rows().unwrap_or(24)).max(1.0);
    (x.clamp(0.0, cols * cw - 1.0), y.clamp(0.0, rows * ch - 1.0))
}

/// Non-finite pointer positions must never reach ghostty across the FFI
/// (a Zig safe build traps on NaN float->int conversion in
/// set_position/encoders); treat them as a no-op at every public entry.
fn pos_finite(x: f32, y: f32) -> bool {
    x.is_finite() && y.is_finite()
}

fn encode_mouse_into(
    sess: &mut Session,
    action: mouse::Action,
    button: Option<mouse::Button>,
    mods: GMods,
    x: f32,
    y: f32,
    any_button: bool,
) -> Result<()> {
    sess.pointer.encode_buf.clear();
    if !pos_finite(x, y) {
        return Ok(());
    }
    let modes = mouse_mode_bits(sess);
    if modes == 0 {
        sess.pointer.last_motion = None;
        return Ok(());
    }
    const BIT_BUTTON: u16 = 1 << 2;
    const BIT_ANY: u16 = 1 << 3;
    const BIT_SGR_PIXELS: u16 = 1 << 7;
    if action == mouse::Action::Motion {
        let wants_motion = (modes & BIT_ANY) != 0 || ((modes & BIT_BUTTON) != 0 && any_button);
        if !wants_motion {
            return Ok(());
        }
    }
    let (cw, ch) = vtask::cell_px(sess);
    let (cw, ch) = (cw.max(1), ch.max(1));
    let cols = u32::from(sess.term.cols().unwrap_or(80)).max(1);
    let rows = u32::from(sess.term.rows().unwrap_or(24)).max(1);
    let screen_width = cols.saturating_mul(cw);
    let screen_height = rows.saturating_mul(ch);
    let key = (screen_width, screen_height, cw, ch);
    let stale = sess.pointer.last_modes != Some(modes);
    let resized = sess.pointer.last_size != Some(key);
    let x = x.clamp(0.0, screen_width as f32 - 1.0);
    let y = y.clamp(0.0, screen_height as f32 - 1.0);
    let cell_motion = action == mouse::Action::Motion && (modes & BIT_SGR_PIXELS) == 0;
    let motion_key = if cell_motion {
        let cx = (x / cw as f32) as u16;
        let cy = (y / ch as f32) as u16;
        let mk = (cx, cy, button, mods, any_button);
        if !stale && !resized && sess.pointer.last_motion == Some(mk) {
            return Ok(());
        }
        Some(mk)
    } else {
        None
    };

    let size = EncoderSize {
        screen_width,
        screen_height,
        cell_width: cw,
        cell_height: ch,
        padding_top: 0,
        padding_bottom: 0,
        padding_right: 0,
        padding_left: 0,
    };
    let PointerState {
        encoder,
        event,
        last_modes,
        last_size,
        last_any_button,
        last_motion,
        encode_buf,
        ..
    } = &mut sess.pointer;
    event.set_action(action);
    event.set_button(button);
    event.set_mods(mods);
    event.set_position(mouse::Position { x, y });
    if stale {
        encoder.set_options_from_terminal(&sess.term);
        *last_modes = Some(modes);
        *last_motion = None;
    }
    if resized {
        encoder.set_size(size);
        *last_size = Some(key);
        *last_motion = None;
    }
    if *last_any_button != Some(any_button) {
        encoder.set_any_button_pressed(any_button);
        *last_any_button = Some(any_button);
    }
    encoder.encode_to_vec(event, encode_buf)?;
    *last_motion = motion_key;
    Ok(())
}

/// Encode one pointer event against the terminal's live mouse modes.
/// Surface-pixel coordinates are relative to the pane's grid origin.
/// Returns the pty bytes without writing (testable without a live child).
pub fn encode_mouse(
    sess: &mut Session,
    action: mouse::Action,
    button: Option<mouse::Button>,
    mods: GMods,
    x: f32,
    y: f32,
    any_button: bool,
) -> Result<Vec<u8>> {
    encode_mouse_into(sess, action, button, mods, x, y, any_button)?;
    Ok(sess.pointer.encode_buf.clone())
}

/// Forward one pointer event to the child (a no-op encode when the
/// terminal modes say the app does not want this event).
pub fn send_mouse(
    sess: &mut Session,
    action: mouse::Action,
    button: Option<mouse::Button>,
    mods: GMods,
    x: f32,
    y: f32,
    any_button: bool,
) -> Result<()> {
    encode_mouse_into(sess, action, button, mods, x, y, any_button)?;
    if !sess.pointer.encode_buf.is_empty() {
        vtask::write(sess, &sess.pointer.encode_buf)?;
    }
    Ok(())
}

/// Route one wheel event (delta in lines, up = positive; surface-pixel pos).
pub fn send_wheel(
    sess: &mut Session,
    lines: f32,
    mods: GMods,
    x: f32,
    y: f32,
    any_button: bool,
) -> Result<()> {
    let Some(notches) = wheel_notches(lines) else {
        return Ok(());
    };
    let route = wheel_route(
        is_mouse_tracking(sess),
        mods.intersects(GMods::SHIFT),
        alt_screen(sess),
    );
    match route {
        WheelRoute::Report => {
            let button = if lines > 0.0 {
                mouse::Button::Four
            } else {
                mouse::Button::Five
            };
            for _ in 0..notches {
                send_mouse(
                    sess,
                    mouse::Action::Press,
                    Some(button),
                    mods,
                    x,
                    y,
                    any_button,
                )?;
            }
        }
        WheelRoute::Arrows => {
            if let Some((key, steps)) = wheel_arrows(lines) {
                let mut single = Vec::with_capacity(8);
                vtask::encode_key_into(
                    sess,
                    |ev| {
                        ev.set_key(key);
                    },
                    &mut single,
                )?;
                if !single.is_empty() {
                    let mut batch = Vec::with_capacity(single.len() * steps);
                    for _ in 0..steps {
                        batch.extend_from_slice(&single);
                    }
                    vtask::write(sess, &batch)?;
                }
            }
        }
        WheelRoute::Viewport => {
            if let Some(delta) = wheel_delta(lines) {
                crate::viewport::scroll_by(sess, delta);
            }
        }
    }
    Ok(())
}

/// Viewport row of a grid-y position (cell rows are uniform height).
fn row_of_y(sess: &Session, y: f32) -> u32 {
    let rows = u32::from(sess.term.rows().unwrap_or(24)).max(1);
    let (_, ch) = vtask::cell_px(sess);
    ((y / ch.max(1) as f32) as u32).min(rows - 1)
}

/// Whether a selection edit may use row-scoped invalidation: only when
/// the engine is fully clean (nothing unconsumed - PTY output, scrolls -
/// that the row scoping would hide) or its only dirt is a phantom
/// selection flag from a previous selection edit of ours. Otherwise the
/// engine holds real pending changes: FULL.
fn may_scope_rows(sess: &Session) -> bool {
    sess.engine_clean || sess.sel_dirt
}

/// Inclusive viewport-row span an anchor->head selection edit can have
/// changed, walking soft-wrap links upward/downward so double/triple-click
/// drags across multi-row wrapped lines never leave stale un-highlighted rows.
/// `None` when the anchor is unknown (drag without our press) -> FULL.
fn drag_span(anchor: Option<u32>, head: u32, sess: &Session) -> Option<(u32, u32)> {
    let a = anchor?;
    let rows = u32::from(sess.term.rows().unwrap_or(24)).max(1);
    let max_y = rows - 1;
    let mut lo = a.min(head).min(max_y);
    while lo > 0 {
        let cont = sess
            .term
            .grid_ref(Point::Viewport(PointCoordinate { x: 0, y: lo }))
            .ok()
            .and_then(|g| g.row().ok())
            .and_then(|r| r.is_wrap_continuation().ok())
            .unwrap_or(false);
        if !cont {
            break;
        }
        lo -= 1;
    }
    let mut hi = a.max(head).min(max_y);
    while hi < max_y {
        let wrapped = sess
            .term
            .grid_ref(Point::Viewport(PointCoordinate { x: 0, y: hi }))
            .ok()
            .and_then(|g| g.row().ok())
            .and_then(|r| r.is_wrapped().ok())
            .unwrap_or(false);
        if !wrapped {
            break;
        }
        hi += 1;
    }
    Some((lo.saturating_sub(1), (hi + 1).min(max_y)))
}

/// Clear the active selection (mouse-grabbing apps own the screen).
pub fn clear_selection(sess: &mut Session) {
    let had = sess.term.selection().map(|s| s.is_some()).unwrap_or(true);
    if !had && sess.sel_span.is_none() {
        sess.sel_anchor = None;
        return; // nothing installed, nothing to repaint
    }
    let _ = sess.term.set_selection(None);
    sess.sel_anchor = None;
    // The estimate covers every row the selection touched; without one
    // (never dragged / not scoped) stay conservative.
    match (sess.sel_span.take(), may_scope_rows(sess)) {
        (Some((a, b)), true) => {
            vtask::invalidate_frame_rows_span(sess, a, b);
            sess.sel_dirt = true;
        }
        _ => vtask::invalidate_frame(sess),
    }
}

/// Snap the viewport back to the live area if the user had scrolled up.
pub fn follow_output(sess: &mut Session) {
    if !sess.term.viewport_active().unwrap_or(true) {
        sess.term.scroll_viewport(ScrollViewport::Bottom);
        vtask::invalidate_frame(sess);
    }
}

/// Press: starts/restarts a selection gesture (multi-click aware).
pub fn select_press(sess: &mut Session, x: f32, y: f32) -> Result<()> {
    if !pos_finite(x, y) {
        return Ok(());
    }
    let (x, y) = clamp_grid_px(sess, x, y);
    let vy = row_of_y(sess, y);
    let old = sess.term.selection()?;
    let grid_ref = sess.term.grid_ref(viewport_point(sess, x, y))?;
    let (cw, _) = vtask::cell_px(sess);
    let elapsed = sess.pointer.t0.elapsed();
    let PointerState { press, gesture, .. } = &mut sess.pointer;
    let sel = press
        .set_repeat_distance(f64::from(cw.max(1)))?
        .set_time(elapsed)?
        .set_position(f64::from(x), f64::from(y))?
        .apply(gesture, &sess.term, grid_ref)?;
    if old.is_none() && sel.is_none() {
        // Plain click on an unselected pane: selection did not change, so
        // skip both set_selection and the full-grid snapshot invalidation.
        sess.sel_anchor = Some(vy);
        sess.sel_span = None;
        return Ok(());
    }
    sess.term.set_selection(sel.as_ref())?;
    if sel.is_none() {
        // Clearing an existing selection via a bare click: scope rebuild to
        // the previously selected rows when the engine is otherwise clean.
        match (sess.sel_span.take(), may_scope_rows(sess)) {
            (Some((a, b)), true) => {
                vtask::invalidate_frame_rows_span(sess, a, b);
                sess.sel_dirt = true;
            }
            _ => vtask::invalidate_frame(sess),
        }
        sess.sel_anchor = Some(vy);
        return Ok(());
    }
    let new_span = drag_span(Some(vy), vy, sess);
    let prev_span = sess.sel_span.take();
    if may_scope_rows(sess) {
        if let Some(span) = new_span {
            let union = match prev_span {
                Some((a, b)) => (a.min(span.0), b.max(span.1)),
                None => span,
            };
            vtask::invalidate_frame_rows_span(sess, union.0, union.1);
            sess.sel_anchor = Some(vy);
            sess.sel_span = Some(span);
            sess.sel_dirt = true;
            return Ok(());
        }
    }
    vtask::invalidate_frame(sess);
    // Record anchor/span AFTER invalidate_frame (which clears stale spans).
    sess.sel_anchor = Some(vy);
    sess.sel_span = new_span;
    // The engine's only dirt now is this selection's phantom flag.
    sess.sel_dirt = true;
    Ok(())
}

/// Drag: extends the active selection (rectangle for Ctrl+Alt drags).
pub fn select_drag(sess: &mut Session, x: f32, y: f32, rectangle: bool) -> Result<()> {
    if !pos_finite(x, y) {
        return Ok(());
    }
    let (x, y) = clamp_grid_px(sess, x, y);
    let grid_ref = sess.term.grid_ref(viewport_point(sess, x, y))?;
    let geometry = {
        let (cw, ch) = vtask::cell_px(sess);
        Geometry {
            columns: u32::from(sess.term.cols().unwrap_or(80)),
            cell_width: cw.max(1),
            padding_left: 0,
            screen_height: u32::from(sess.term.rows().unwrap_or(24)).saturating_mul(ch.max(1)),
        }
    };
    let vy = row_of_y(sess, y);
    let old = sess.term.selection()?;
    let sel = sess
        .pointer
        .drag
        .set_position(f64::from(x), f64::from(y))?
        .set_rectangle(rectangle)?
        .apply(&mut sess.pointer.gesture, &sess.term, grid_ref, geometry)?;
    // Within-cell motion keeps the snapped selection identical: skip
    // the engine write AND the invalidation entirely.
    let changed = match (&old, &sel) {
        (Some(o), Some(n)) => !o.equals(&sess.term, n)?,
        (None, None) => false,
        _ => true,
    };
    if !changed {
        return Ok(());
    }
    sess.term.set_selection(sel.as_ref())?;
    // A drag edits at most the span between anchor and head (slightly
    // widened: snap moves an endpoint a row); rebuilding the previous
    // span too covers a head that jumped rows. Scoping needs a clean
    // engine or a fresh span (content would defeat it); no anchor ->
    // FULL regardless.
    match (drag_span(sess.sel_anchor, vy, sess), may_scope_rows(sess)) {
        (Some(span), true) => {
            let union = match sess.sel_span {
                Some((a, b)) => (a.min(span.0), b.max(span.1)),
                None => span,
            };
            vtask::invalidate_frame_rows_span(sess, union.0, union.1);
            sess.sel_span = Some(span);
            // Selection-only dirt again (set_selection's phantom FULL).
            sess.sel_dirt = true;
        }
        _ => vtask::invalidate_frame(sess),
    }
    Ok(())
}

/// Release: finishes the gesture; keeps the final selection installed.
/// `ReleaseEvent::apply` takes `&Terminal` read-only and never modifies
/// terminal or selection state, so no snapshot invalidation is needed.
pub fn select_release(sess: &mut Session, x: f32, y: f32) -> Result<()> {
    sess.sel_anchor = None;
    if !pos_finite(x, y) {
        return Ok(());
    }
    let (x, y) = clamp_grid_px(sess, x, y);
    let grid_ref = sess.term.grid_ref(viewport_point(sess, x, y)).ok();
    sess.pointer
        .release
        .apply(&mut sess.pointer.gesture, &sess.term, grid_ref)?;
    Ok(())
}

/// Plain text of the active selection ("" when none); unwrapped and
/// right-trimmed, ready for the clipboard.
pub fn selection_text(sess: &mut Session) -> Result<String> {
    let Some(sel) = sess.term.selection()? else {
        return Ok(String::new());
    };
    let opts = FormatterOptions::new()
        .with_format(Format::Plain)
        .with_unwrap(true)
        .with_trim(true)
        .with_selection(&sel);
    let mut fmt = Formatter::new(&sess.term, opts)?;
    let bytes = fmt.format_alloc(None)?;
    Ok(String::from_utf8_lossy(bytes.as_ref()).into_owned())
}
