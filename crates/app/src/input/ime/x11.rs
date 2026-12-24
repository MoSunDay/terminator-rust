//! Repair only a visible XIM panel overlapping the input row, and only while
//! composing and an X11 window belonging to this process owns focus. Checked
//! protocol replies tolerate windows disappearing without a global Xlib error
//! handler.
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use anyhow::Result;
use egui::{pos2, vec2, Context, Pos2, Rect};
use x11rb::connection::Connection;
use x11rb::protocol::{randr, xproto::*};
use x11rb::rust_connection::RustConnection;

use super::popup::{avoid_row, decide_move, follow_row};

/// How long the cached candidate identity survives the panel measuring as
/// non-VIEWABLE: the IME briefly unmaps it while redrawing the list.
const CANDIDATE_GRACE: Duration = Duration::from_millis(150);

/// Full-tree probe throttle: scanning every root child costs a round-trip
/// per window, so misses re-probe at most every 50ms.
const PROBE_EVERY: Duration = Duration::from_millis(50);

struct State {
    conn: RustConnection,
    root: Window,
    pid_atom: Atom,
    candidate: Option<Window>,
    last_probe: Instant,
    /// Last root-px position WE commanded for `candidate` (None until the
    /// first move) - the idempotence latch input.
    commanded: Option<Pos2>,
    /// When `candidate` last measured as a visible panel.
    last_seen: Instant,
    classes: &'static [&'static str],
}

fn connect() -> Option<State> {
    let modifiers = std::env::var("XMODIFIERS").ok()?;
    let classes: &[&str] = match modifiers.as_str() {
        "@im=ibus" => &["ibus-ui-gtk3"],
        "@im=fcitx" | "@im=fcitx5" => &["fcitx", "fcitx5"],
        _ => return None,
    };
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen].root;
    let pid_atom = conn
        .intern_atom(false, b"_NET_WM_PID")
        .ok()?
        .reply()
        .ok()?
        .atom;
    Some(State {
        conn,
        root,
        pid_atom,
        candidate: None,
        last_probe: Instant::now(),
        commanded: None,
        last_seen: Instant::now(),
        classes,
    })
}

fn panel(s: &State, window: Window) -> Result<Option<Rect>> {
    let attrs = s.conn.get_window_attributes(window)?.reply()?;
    if attrs.map_state != MapState::VIEWABLE || !attrs.override_redirect {
        return Ok(None);
    }
    let class = s
        .conn
        .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 128)?
        .reply()?;
    let matches = class.value.split(|b| *b == 0).any(|name| {
        s.classes
            .iter()
            .any(|class| name.eq_ignore_ascii_case(class.as_bytes()))
    });
    if !matches {
        return Ok(None);
    }
    let geo = s.conn.get_geometry(window)?.reply()?;
    let at = s
        .conn
        .translate_coordinates(window, s.root, 0, 0)?
        .reply()?;
    Ok(Some(Rect::from_min_size(
        pos2(f32::from(at.dst_x), f32::from(at.dst_y)),
        vec2(f32::from(geo.width), f32::from(geo.height)),
    )))
}

/// Monitor containing `caret` (root px); `None` when RandR lists none.
fn monitor_of(s: &State, caret: &Rect) -> Result<Option<Rect>> {
    let monitors = randr::get_monitors(&s.conn, s.root, true)?.reply()?;
    Ok(monitors
        .monitors
        .iter()
        .map(|m| {
            Rect::from_min_size(
                pos2(f32::from(m.x), f32::from(m.y)),
                vec2(f32::from(m.width), f32::from(m.height)),
            )
        })
        .find(|m| m.contains(caret.center())))
}

/// Chase the panel toward the caret row while composing. Purely idempotent
/// once settled: a move is issued only when `decide_move` says the panel is
/// not where we last put it (or the target genuinely moved), so the IME
/// server's own repositioning no longer starts a per-frame tug-of-war.
/// Returns the panel-vanish cancel signal: `true` = the chased panel
/// vanished while composing (see the `None =>` arm below).
fn repair(s: &mut State, local_caret: Rect, composing: bool) -> Result<bool> {
    // No work at all outside composition (the overlap branch is
    // composing-only too); this also skips the per-frame X round-trips
    // (get_input_focus/pid) on ordinary frames. Clearing the chase here
    // resets the panel identity between compositions so a stale window
    // never reports a vanish on the next one.
    if !composing {
        s.candidate = None;
        s.commanded = None;
        return Ok(false);
    }
    let focus = s.conn.get_input_focus()?.reply()?.focus;
    if focus == 0 || focus == 1 {
        return Ok(false);
    }
    let pid = s
        .conn
        .get_property(false, focus, s.pid_atom, AtomEnum::CARDINAL, 0, 1)?
        .reply()?;
    if pid.value32().and_then(|mut v| v.next()) != Some(std::process::id()) {
        return Ok(false);
    }
    let at = s.conn.translate_coordinates(focus, s.root, 0, 0)?.reply()?;
    let caret = local_caret.translate(vec2(f32::from(at.dst_x), f32::from(at.dst_y)));
    let cached = s
        .candidate
        .and_then(|w| panel(s, w).ok().flatten().map(|p| (w, p)));
    let candidate = match cached {
        Some(found) => {
            s.last_seen = Instant::now();
            Some(found)
        }
        // Briefly unmapped while the IME redraws candidates: keep the
        // identity and re-check on the next frame (only if we were actually
        // tracking a candidate window; a fresh composition must probe).
        None if s.candidate.is_some() && s.last_seen.elapsed() < CANDIDATE_GRACE => {
            return Ok(false);
        }
        None => {
            let had = s.candidate.is_some();
            s.candidate = None;
            s.commanded = None;
            if s.last_probe.elapsed() < PROBE_EVERY {
                return Ok(false);
            }
            s.last_probe = Instant::now();
            let windows = s.conn.query_tree(s.root)?.reply()?.children;
            let candidates: Vec<_> = windows
                .into_iter()
                .filter_map(|w| panel(s, w).ok().flatten().map(|p| (w, p)))
                .collect();
            // Ambiguous panel ownership (e.g. an input-method menu is open): leave
            // those windows alone rather than moving an unrelated popup.
            if candidates.len() == 1 {
                s.last_seen = Instant::now();
                candidates.into_iter().next()
            } else if candidates.is_empty() && had {
                // The panel we were chasing is unmapped and nothing took
                // its place: the server cancelled the composition
                // silently (Escape/BackSpace empty preedit fires no
                // preedit-done); this disappearance is the only cancel
                // signal the client gets.
                return Ok(true);
            } else {
                // Panel not mapped yet / ambiguous menu: re-check next frame.
                return Ok(false);
            }
        }
    };
    let Some((window, bounds)) = candidate else {
        return Ok(false);
    };
    s.candidate = Some(window);
    // Both branches are composing-only by construction (the guard above);
    // a panel parked far from the caret row (XIM servers that ignore the
    // spot under preedit callbacks, libX11 bug 1580) is pulled next to it.
    let monitor = monitor_of(s, &caret)?;
    let target = if bounds.bottom() > caret.top() && bounds.top() < caret.bottom() {
        monitor.and_then(|m| avoid_row(caret, bounds, m))
    } else {
        monitor.and_then(|m| follow_row(caret, bounds, m))
    };
    let Some(target) = target else {
        return Ok(false);
    };
    match decide_move(bounds.min, s.commanded, target) {
        None => Ok(false),
        Some(at) => {
            s.conn
                .configure_window(
                    window,
                    &ConfigureWindowAux::new()
                        .x(at.x.round() as i32)
                        .y(at.y.round() as i32),
                )?
                .check()?;
            s.conn.flush()?;
            s.commanded = Some(at);
            Ok(false)
        }
    }
}

// Force a real X FocusOut/FocusIn pair for the focused top-level window
// owned by this process. winit's X11 backend XUnsetICFocus/XSetICFocus the
// SAME ic from its XI FocusOut/FocusIn handlers, and that pair is what
// resets the ibus server-side preedit state after a commit - recreating
// the context instead wedges the server (see ime::restart_after_commit).
struct BounceConn {
    conn: RustConnection,
    root: Window,
    pid_atom: Atom,
}

fn connect_bounce() -> Result<BounceConn> {
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let pid_atom = conn.intern_atom(false, b"_NET_WM_PID")?.reply()?.atom;
    Ok(BounceConn {
        conn,
        root,
        pid_atom,
    })
}

thread_local! {
    /// Window whose focus the bounce is holding (set by the FocusOut half).
    static BOUNCE: Cell<Window> = const { Cell::new(0) };
    /// Persistent X11 connection for focus-bounce (avoids 3x reconnect per commit).
    static BOUNCE_CONN: RefCell<Option<BounceConn>> = const { RefCell::new(None) };
}

fn with_bounce_conn<R>(f: impl Fn(&BounceConn) -> Result<R>) -> Result<R> {
    BOUNCE_CONN.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.is_none() {
            *guard = Some(connect_bounce()?);
        }
        if let Some(bc) = guard.as_ref() {
            if let Ok(val) = f(bc) {
                return Ok(val);
            }
        }
        // Connection went stale: reconnect once and retry.
        *guard = None;
        let fresh = connect_bounce()?;
        let res = f(&fresh);
        if res.is_ok() {
            *guard = Some(fresh);
        }
        res
    })
}

fn focused_self(bc: &BounceConn) -> Result<Option<Window>> {
    let win = bc.conn.get_input_focus()?.reply()?.focus;
    if win == 0 || win == 1 || win == bc.root {
        return Ok(None);
    }
    // Never bounce another process's window (focus can race a switch).
    let pid = bc
        .conn
        .get_property(false, win, bc.pid_atom, AtomEnum::CARDINAL, 0, 1)?
        .reply()?;
    Ok((pid.value32().and_then(|mut v| v.next()) == Some(std::process::id())).then_some(win))
}

fn set_focus(conn: &RustConnection, win: Window) -> Result<()> {
    conn.set_input_focus(InputFocus::PARENT, win, Time::CURRENT_TIME)?
        .check()?;
    conn.flush()?;
    Ok(())
}

/// FocusOut half of the XIM re-arm: move focus to the root while remembering
/// this process's focused top-level window. Returns true when the bounce was
/// actually started (a focused self was found and focus moved to root);
/// false when this process holds no focused window - nothing to bounce, and
/// the eventual FocusIn arms the ic anyway.
pub(crate) fn begin_focus_bounce() -> bool {
    if super::is_wayland() {
        return false;
    }
    with_bounce_conn(|bc| {
        let Some(win) = focused_self(bc)? else {
            return Ok(false);
        };
        set_focus(&bc.conn, bc.root)?;
        BOUNCE.with(|b| b.set(win));
        Ok(true)
    })
    .unwrap_or(false)
}

/// FocusIn half: winit's X11 backend only calls XSetICFocus from this event,
/// which is what (re)arms the ic the bounce defocused.
pub(crate) fn finish_focus_bounce() {
    if super::is_wayland() {
        BOUNCE.with(|b| b.set(0));
        return;
    }
    let win = BOUNCE.with(Cell::get);
    if win == 0 {
        return;
    }
    BOUNCE.with(|b| b.set(0));
    let _ = with_bounce_conn(|bc| set_focus(&bc.conn, win));
}

/// One pass of the panel chase (see [`repair`]). Returns the panel-vanish
/// cancel signal: `true` when the chased candidate panel unmapped
/// mid-composition with nothing taking its place - only meaningful while
/// `composing` (outside it the chase is reset and never reports).
pub fn sync(ctx: &Context, caret: Rect, composing: bool) -> bool {
    if super::is_wayland() {
        return false;
    }
    thread_local! {
        static STATE: RefCell<Option<State>> = RefCell::new(connect());
    }
    if !ctx.input(|i| i.focused) {
        if !composing {
            STATE.with(|state| {
                if let Some(st) = state.borrow_mut().as_mut() {
                    st.candidate = None;
                    st.commanded = None;
                }
            });
        }
        return false;
    }
    STATE.with(|state| {
        let mut guard = state.borrow_mut();
        let Some(st) = guard.as_mut() else {
            return false;
        };
        let vanished = repair(st, caret * ctx.pixels_per_point(), composing).unwrap_or(false);
        if composing {
            crate::render::cadence::request_root_after(ctx, Duration::from_millis(16));
        }
        vanished
    })
}
