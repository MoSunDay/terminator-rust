//! egui key/text events -> terminal input, after global shortcut routing.

use egui::{Context, Event, ImeEvent};
use layout_tree::PaneId;
use libghostty_vt::key::{Action as GAction, Key as GKey, Mods as GMods};
use log::warn;
use vt_pane::{task as vtask, Session};

use crate::actions;
use crate::input::keymap::{
    alt_keyed_chars, ghostty_key, ghostty_mods, is_command_key, key_char, produces_text, to_skey,
    to_smods,
};
use crate::input::scroll;
use crate::session_map::SessionMap;
use crate::state::{self, Action, AppState, UiState};

/// Ghostty key for a plain character (letters, digits); None otherwise.
pub fn key_from_char(c: char) -> Option<GKey> {
    let g = match c {
        'a' | 'A' => GKey::A,
        'b' | 'B' => GKey::B,
        'c' | 'C' => GKey::C,
        'd' | 'D' => GKey::D,
        'e' | 'E' => GKey::E,
        'f' | 'F' => GKey::F,
        'g' | 'G' => GKey::G,
        'h' | 'H' => GKey::H,
        'i' | 'I' => GKey::I,
        'j' | 'J' => GKey::J,
        'k' | 'K' => GKey::K,
        'l' | 'L' => GKey::L,
        'm' | 'M' => GKey::M,
        'n' | 'N' => GKey::N,
        'o' | 'O' => GKey::O,
        'p' | 'P' => GKey::P,
        'q' | 'Q' => GKey::Q,
        'r' | 'R' => GKey::R,
        's' | 'S' => GKey::S,
        't' | 'T' => GKey::T,
        'u' | 'U' => GKey::U,
        'v' | 'V' => GKey::V,
        'w' | 'W' => GKey::W,
        'x' | 'X' => GKey::X,
        'y' | 'Y' => GKey::Y,
        'z' | 'Z' => GKey::Z,
        '0' => GKey::Digit0,
        '1' => GKey::Digit1,
        '2' => GKey::Digit2,
        '3' => GKey::Digit3,
        '4' => GKey::Digit4,
        '5' => GKey::Digit5,
        '6' => GKey::Digit6,
        '7' => GKey::Digit7,
        '8' => GKey::Digit8,
        '9' => GKey::Digit9,
        _ => return None,
    };
    Some(g)
}

/// Send one plain character through the key encoder (Text path).
fn send_char(pane: PaneId, sess: &mut Session, c: char) {
    let key = key_from_char(c);
    let res = vtask::send_key(sess, |ev| {
        ev.set_action(GAction::Press);
        if let Some(k) = key {
            ev.set_key(k);
        }
        ev.set_mods(GMods::empty());
        ev.set_utf8(Some(c.to_string()));
    });
    if let Err(e) = res {
        warn!("send char to pane {pane}: {e}");
    } else {
        // Typing snaps the viewport back to the live area (desktop habit).
        vt_pane::mouse::follow_output(sess);
    }
}

fn send_keypress(pane: PaneId, sess: &mut Session, key: GKey, mods: GMods, utf8: Option<String>) {
    let res = vtask::send_key(sess, |ev| {
        ev.set_action(GAction::Press);
        ev.set_key(key);
        ev.set_mods(mods);
        ev.set_utf8(utf8);
    });
    if let Err(e) = res {
        warn!("send key to pane {pane}: {e}");
    } else {
        vt_pane::mouse::follow_output(sess);
    }
}

/// Best-effort clipboard read for the Ctrl+Shift+V paste shortcut; empty
/// on any failure (egui 0.36 exposes no clipboard-read on Context).
fn read_clipboard() -> String {
    arboard::Clipboard::new()
        .and_then(|mut c| c.get_text())
        .unwrap_or_default()
}

fn copy_focused(ctx: &Context, st: &AppState, sess: &mut SessionMap, chord: Option<GMods>) {
    log::debug!("copy dispatch: {chord:?}");
    if let Some(text) = actions::focused_selection_text(st, sess) {
        ctx.copy_text(text);
    } else if let Some(mods) = chord {
        let pane = st
            .win()
            .and_then(|w| w.tree.tabs.get(w.tree.active_tab))
            .map(|t| t.focused);
        if let Some(s) = pane.and_then(|p| sess.map.get_mut(&p)) {
            if vt_pane::mouse::is_mouse_tracking(s) {
                if let Err(e) = super::copy_chord::forward(s, mods) {
                    warn!("copy chord: {e}");
                }
            }
        }
    }
}

/// Frame-level input dispatch: shortcuts first, then terminal input.
///
/// `ui` is the app-global UI state (quit flag); per-window input state
/// (`mods_frame_end`) is reached through the active window of `st`.
pub fn handle(
    ctx: &Context,
    st: &mut AppState,
    sess: &mut SessionMap,
    ui: &mut UiState,
    dirty: &mut bool,
) {
    // Per-event mods start from the state at the START of this batch: the
    // previous frame's end, captured BEFORE the text-field early return so
    // it stays current. `i.modifiers` is the POST-batch aggregate and is
    // never used per-event; mods_at below advances over the batch's
    // ModifiersChanged marks instead. Why it matters: a fast bare Ctrl+C is
    // folded by egui-winit into Event::Copy with no Key event, and when the
    // ctrl-down marks landed in an earlier frame, trusting `i.modifiers`
    // (or a stale seed) makes the folded Copy look modifier-less and
    // silently reroutes SIGINT to the clipboard path.
    // NOTE: `ui` here is the app-GLOBAL UiState (apply_action needs
    // ui.quitting); the per-event mod seed lives in the ACTIVE window's
    // WindowUi, reached through `st`.
    let mods_at_start = st
        .win()
        .map(|w| w.ui.mods_frame_end)
        .unwrap_or(egui::Modifiers::NONE);
    if let Some(w) = st.win_mut() {
        w.ui.mods_frame_end = ctx.input(|i| i.modifiers);
    }
    // BEFORE the editor early-return: an IME commit can belong to a rename
    // editor, whose IME event is otherwise consumed by the TextEdit. Every
    // X11/XIM commit needs the context re-arm below or the NEXT composition
    // never reaches the app (e2e-ime M3b).
    let ime_reset = ctx.input(|i| {
        i.events.iter().any(|ev| {
            matches!(ev, Event::Ime(ImeEvent::Commit(_)))
                || (matches!(ev, Event::Ime(ImeEvent::Preedit { text, .. }) if text.is_empty())
                    && st.win().is_some_and(|w| w.ui.ime.is_some()))
        })
    });
    if let Some(w) = st.win_mut() {
        crate::input::ime::finish_rearm(ctx, &mut w.ui);
        if ime_reset {
            crate::input::ime::restart_after_commit(ctx, &mut w.ui);
        }
    }
    // XIM cancels are SILENT: emptying the preedit with Escape/BackSpace
    // fires no winit event (ibus clears its side, the panel hides, but
    // no preedit-done reaches the client), so a latched composition
    // would keep painting a stale preedit - and at the bottom row the
    // stale preview scroll - until the grid cursor happens to move. A
    // raw Key press proves the composition is gone: while one is live
    // XIM filters every key press away from the app (e2e-ime M1). Drop
    // the latch on the first raw key, whichever it is - a still-live
    // composition's next preedit update simply re-latches.
    #[cfg(target_os = "linux")]
    if !crate::input::ime::is_wayland() && st.win().is_some_and(|w| w.ui.ime.is_some()) {
        let raw_key = ctx.input(|i| {
            i.events
                .iter()
                .any(|ev| matches!(ev, Event::Key { pressed: true, .. }))
        });
        if raw_key {
            if let Some(w) = st.win_mut() {
                w.ui.ime = None;
                w.ui.ime_pos = None;
            }
        }
    }
    if ctx.egui_wants_keyboard_input() {
        // A text field has focus and owns IME; any stale pane preedit
        // must not linger (the overlay would keep painting).
        if let Some(w) = st.win_mut() {
            w.ui.ime = None;
            w.ui.ime_pos = None;
        }
        return; // a text field has focus; let it keep the keys
    }
    if st.win().is_some_and(|w| w.ui.close_dialog.is_some()) {
        // The window-close dialog is modal for pane input: no key, paste
        // or clipboard chord may reach the child underneath it. The dialog
        // itself dismisses on Esc inside its own pass (later in the frame),
        // which works because this return does not remove input events.
        return;
    }
    // Reused thread-local buffer: key event volume is low, but the old
    // `events.clone()` still malloc'd a fresh Vec per window pass.
    thread_local! {
        static EVENTS: std::cell::RefCell<Vec<egui::Event>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    let mut events = EVENTS.with(|b| std::mem::take(&mut *b.borrow_mut()));
    ctx.input(|i| events.extend_from_slice(&i.events));
    // advance over ModifiersChanged marks; see the seeding note above
    let mut mods_at = mods_at_start;
    let mut alt_chars = alt_keyed_chars(&events);
    // Detect AltGr / Level3 composed characters: when an Alt-modified Key press
    // is paired with a Text event whose character differs from the bare ASCII
    // key_char (e.g. AltGr+Q -> '@' or AltGr+E -> '€'), let Event::Text deliver
    // the composed symbol instead of also encoding an ESC-prefixed Alt+key.
    let altgr_text_present = events.iter().any(|ev| {
        matches!(ev, Event::Text(t) if !t.is_empty() && !t.chars().next().is_some_and(|c| alt_chars.contains(&c.to_ascii_lowercase())))
    });
    let win_id = st.win().map(|w| w.id);
    for ev in events.drain(..) {
        // A shortcut earlier in this batch may have closed/removed this
        // secondary window: stop immediately (still returning EVENTS below).
        if st.win().map(|w| w.id) != win_id {
            break;
        }
        if let Event::ModifiersChanged(m) = ev {
            mods_at = m;
            continue;
        }
        // Re-read the focused pane dynamically per event: an earlier shortcut
        // in the same frame batch (NewTab, Split*, CycleFocus, Prev/NextTab,
        // ClosePane) moves focus, so follow-up text/keys must target the NEW
        // focused pane rather than the stale pre-batch one.
        let focused = st.win().and_then(|w| {
            let tab = w.tree.active_tab.min(w.tree.tabs.len().saturating_sub(1));
            w.tree.tabs.get(tab).map(|t| t.focused)
        });
        match ev {
            Event::Paste(text) => {
                // Bare Ctrl+V is quoted-insert in the child, not a paste
                // (Ctrl+Shift+V is the terminal paste shortcut).
                if mods_at.ctrl && !mods_at.mac_cmd && !mods_at.shift {
                    if let Some(p) = focused {
                        if let Some(s) = sess.map.get_mut(&p) {
                            if let Some(gk) = key_from_char('v') {
                                send_keypress(p, s, gk, ghostty_mods(&mods_at), None);
                            }
                        }
                    }
                } else if let Some(p) = focused {
                    if let Some(s) = sess.map.get_mut(&p) {
                        if let Err(e) = vtask::paste(s, &text) {
                            warn!("paste to pane {p}: {e}");
                        } else {
                            vt_pane::mouse::follow_output(s);
                        }
                    }
                }
            }
            Event::Copy | Event::Cut => {
                // egui-winit folds ctrl/cmd+C/X into clipboard events; bare
                // Ctrl combos must still reach the child (SIGINT, ^X), so
                // only Shift / dedicated-key / macOS-Cmd forms act on the
                // clipboard.
                if mods_at.ctrl && !mods_at.mac_cmd && !mods_at.shift {
                    let c = if matches!(ev, Event::Cut) { 'x' } else { 'c' };
                    if let Some(p) = focused {
                        if let Some(s) = sess.map.get_mut(&p) {
                            if let Some(gk) = key_from_char(c) {
                                send_keypress(p, s, gk, ghostty_mods(&mods_at), None);
                            }
                        }
                    }
                } else {
                    let chord = (matches!(ev, Event::Copy)
                        && (mods_at.mac_cmd || (mods_at.ctrl && mods_at.shift)))
                        .then(|| ghostty_mods(&mods_at));
                    copy_focused(ctx, st, sess, chord);
                }
            }
            Event::Text(t) => {
                // Alt+letter also emits a Text event on X11; consume at most
                // ONE matching entry per Alt-key press so a subsequent plain
                // key in the same frame is never swallowed.
                if t.chars().count() == 1 {
                    if let Some(c) = t.chars().next() {
                        if let Some(pos) = alt_chars
                            .iter()
                            .position(|&ac| ac == c.to_ascii_lowercase())
                        {
                            alt_chars.remove(pos);
                            continue;
                        }
                    }
                }
                if let Some(p) = focused {
                    if let Some(s) = sess.map.get_mut(&p) {
                        for c in t.chars() {
                            send_char(p, s, c);
                        }
                    }
                }
            }
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => {
                if let Some(sk) = to_skey(key) {
                    if let Some(action) = state::route_shortcut(to_smods(&modifiers), sk) {
                        if action == Action::Paste {
                            // Paste needs clipboard access, which lives here.
                            let text = read_clipboard();
                            if !text.is_empty() {
                                if let Some(p) = focused {
                                    if let Some(s) = sess.map.get_mut(&p) {
                                        if let Err(e) = vtask::paste(s, &text) {
                                            warn!("paste to pane {p}: {e}");
                                        } else {
                                            vt_pane::mouse::follow_output(s);
                                        }
                                    }
                                }
                            }
                            continue;
                        }
                        if action == Action::Copy {
                            copy_focused(ctx, st, sess, Some(ghostty_mods(&modifiers)));
                            continue;
                        }
                        if action == Action::Quit {
                            // Global exit (Ctrl+Shift+Q); the WM-close path
                            // persists state in ui() before shutdown. Sent to
                            // ROOT so the press also quits from a secondary
                            // window (its own close only drops that window).
                            ctx.send_viewport_cmd_to(
                                egui::ViewportId::ROOT,
                                egui::ViewportCommand::Close,
                            );
                            continue;
                        }
                        if action == Action::NewWindow {
                            crate::windows::spawn(st, sess, dirty);
                            continue;
                        }
                        actions::apply_action(st, sess, ui, action, dirty);
                        continue;
                    }
                }
                // Shift+PageUp/PageDown/Home/End review local scrollback
                // (GNOME Terminal habit); all other combos reach the child.
                if let Some(p) = focused {
                    if let Some(s) = sess.map.get_mut(&p) {
                        if scroll::handle_key(s, key, &modifiers) {
                            continue;
                        }
                    }
                }
                if !is_command_key(&modifiers) && produces_text(key) {
                    continue; // the matching Event::Text carries the character
                }
                // AltGr composed symbol (Alt without Ctrl/Cmd, accompanied by a
                // non-matching Event::Text such as '@' or '€'): let Event::Text
                // emit the symbol without also emitting ESC+<key>.
                if modifiers.alt
                    && !modifiers.ctrl
                    && !modifiers.mac_cmd
                    && produces_text(key)
                    && altgr_text_present
                {
                    continue;
                }
                let Some(gk) = ghostty_key(key) else { continue };
                let mods = ghostty_mods(&modifiers);
                // The legacy encoder drops Alt+printable unless utf8 is set.
                let utf8 = if mods.intersects(GMods::ALT) {
                    key_char(key, modifiers.shift).map(String::from)
                } else {
                    None
                };
                if let Some(p) = focused {
                    if let Some(s) = sess.map.get_mut(&p) {
                        send_keypress(p, s, gk, mods, utf8);
                    }
                }
            }
            Event::Ime(ImeEvent::Preedit { text, .. }) => {
                // An empty preedit is the composition-ended signal on X11.
                if let Some(w) = st.win_mut() {
                    // Handling a pane composition proves no editor is
                    // composing: drop any stale editor latch/grace so the
                    // editor chase cannot keep running for this window.
                    crate::input::ime::clear_editor_latch(&mut w.ui);
                    w.ui.ime = if text.is_empty() {
                        None
                    } else {
                        Some(text.clone())
                    };
                    // The next render re-latches the composition cursor:
                    // XIM sends no event when a preedit empties (BackSpace
                    // on the last syllable), so the pane render must be
                    // able to tell a fresh composition from a stale one.
                    w.ui.ime_pos = None;
                }
            }
            Event::Ime(ImeEvent::Commit(text)) => {
                // IME commit: raw UTF-8 bytes straight to the child -
                // never through the key encoder (it mangles multi-byte
                // text) nor bracketed paste. Plain text: no shortcut
                // routing, no scroll intercept.
                if let Some(w) = st.win_mut() {
                    crate::input::ime::clear_editor_latch(&mut w.ui);
                    w.ui.ime = None;
                    w.ui.ime_pos = None;
                }
                if let Some(p) = focused {
                    if let Some(s) = sess.map.get_mut(&p) {
                        if let Err(e) = vtask::write(s, text.as_bytes()) {
                            warn!("ime commit to pane {p}: {e}");
                        } else {
                            vt_pane::mouse::follow_output(s);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    // Buffer put-back: the loop above must keep its no-early-return
    // shape (only `continue`); a `return` would leak the take and
    // silently revert this pass to per-call allocation.
    EVENTS.with(|b| *b.borrow_mut() = events);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_map::session_map;
    use crate::state::{fresh_state, ui_state};
    use egui::{Modifiers, RawInput};
    use vt_pane::Session;
    use vt_pane::SessionOpts;

    /// Pane 1 focused, running `stty -isig; echo READY; cat` on a real
    /// pty: with ISIG off, ^C reaches cat as a plain byte and the tty
    /// echoes it in caret notation, so the grid proves what the pty got.
    /// Skips when no pty is available.
    fn harness() -> Option<(AppState, SessionMap, UiState)> {
        let opts = SessionOpts::command(
            20,
            5,
            vec![
                "sh".to_string(),
                "-c".to_string(),
                "stty -isig; echo READY; cat".to_string(),
            ],
        );
        match vtask::spawn_session(&opts) {
            Ok(s) => {
                let mut sess = session_map();
                sess.map.insert(1, s);
                Some((fresh_state(), sess, ui_state()))
            }
            Err(e) => {
                eprintln!("skip: {e}");
                None
            }
        }
    }

    /// One synthetic egui pass carrying the event + modifiers, then the
    /// normal frame-level dispatch.
    fn dispatch(
        ctx: &Context,
        mods: Modifiers,
        ev: Event,
        st: &mut AppState,
        sess: &mut SessionMap,
        ui: &mut UiState,
    ) {
        // egui 0.36 has no modifiers field on RawInput; modifier state is
        // carried by ModifiersChanged events (as egui-winit delivers them).
        let input = RawInput {
            events: vec![Event::ModifiersChanged(mods), ev],
            ..Default::default()
        };
        ctx.begin_pass(input);
        let mut dirty = false;
        handle(ctx, st, sess, ui, &mut dirty);
        let mut out = ctx.end_pass();
        // Nothing paints this context: discard the first-pass font texture
        // delta instead of tripping its drop-time unapplied-delta assert.
        out.textures_delta.clear();
    }

    fn grid_text(s: &mut Session) -> String {
        let _ = vtask::pump(s);
        match vtask::frame(s) {
            Ok(f) => f.cells.iter().flatten().map(|c| c.text.as_str()).collect(),
            Err(_) => String::new(),
        }
    }

    /// Pump until the grid shows the needle (stty settled, echo alive).
    fn wait_grid(s: &mut Session, needle: &str) -> bool {
        for _ in 0..100 {
            if grid_text(s).contains(needle) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn bare_ctrl_copy_sends_interrupt_to_pty() {
        let Some((mut st, mut sess, mut ui)) = harness() else {
            return;
        };
        let ctx = Context::default();
        {
            let Some(s) = sess.map.get_mut(&1) else {
                return;
            };
            assert!(wait_grid(s, "READY"), "session did not start echoing");
        }
        dispatch(
            &ctx,
            Modifiers::CTRL,
            Event::Copy,
            &mut st,
            &mut sess,
            &mut ui,
        );
        let Some(s) = sess.map.get_mut(&1) else {
            return;
        };
        // The tty driver echoes the raw \x03 in caret notation.
        assert!(wait_grid(s, "^C"), "pty never saw the ^C byte");
    }

    #[test]
    fn ctrl_shift_copy_stays_on_clipboard() {
        let Some((mut st, mut sess, mut ui)) = harness() else {
            return;
        };
        let ctx = Context::default();
        {
            let Some(s) = sess.map.get_mut(&1) else {
                return;
            };
            assert!(wait_grid(s, "READY"), "session did not start echoing");
        }
        dispatch(
            &ctx,
            Modifiers::CTRL | Modifiers::SHIFT,
            Event::Copy,
            &mut st,
            &mut sess,
            &mut ui,
        );
        // Empty selection -> clipboard path is a no-op; nothing may reach
        // the pty and cat must still be alive.
        let Some(s) = sess.map.get_mut(&1) else {
            return;
        };
        for _ in 0..30 {
            let text = grid_text(s);
            assert!(
                !text.contains("^C"),
                "ctrl+shift leaked ^C to the pty: {text:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(s.exit.is_none(), "cat died without SIGINT");
    }

    #[test]
    fn command_copy_reaches_mouse_owned_selection_as_super_c() {
        let opts = SessionOpts::command(80, 5, vec![
            "sh".into(), "-c".into(),
            "stty raw -echo; printf READY; dd bs=1 count=7 2>/dev/null | od -An -tx1 | tr -s ' '; sleep 1".into(),
        ]);
        let mut session = vtask::spawn_session(&opts).expect("PTY");
        assert!(wait_grid(&mut session, "READY"));
        session.term.vt_write(b"\x1b[?1002h\x1b[>1u");
        let mut sess = session_map();
        sess.map.insert(1, session);
        let mut st = fresh_state();
        let mut ui = ui_state();
        dispatch(
            &Context::default(),
            Modifiers::MAC_CMD | Modifiers::COMMAND,
            Event::Copy,
            &mut st,
            &mut sess,
            &mut ui,
        );
        let session = sess.map.get_mut(&1).unwrap();
        assert!(
            wait_grid(session, "1b 5b 39 39 3b 39 75"),
            "expected CSI 99;9u, got {}",
            grid_text(session)
        );
        vtask::terminate(session);
    }

    #[test]
    fn mac_command_copy_exports_selected_text() {
        let Some((mut st, mut sess, mut ui)) = harness() else {
            return;
        };
        let s = sess.map.get_mut(&1).expect("pane");
        assert!(wait_grid(s, "READY"), "session did not start echoing");
        let (cw, _) = vtask::cell_px(s);
        vt_pane::mouse::select_press(s, 0.0, 0.0).expect("selection start");
        vt_pane::mouse::select_drag(s, cw as f32 * 5.0, 0.0, false).expect("selection drag");
        vt_pane::mouse::select_release(s, cw as f32 * 5.0, 0.0).expect("selection end");

        for mods in [
            Modifiers::MAC_CMD | Modifiers::COMMAND,
            Modifiers::MAC_CMD | Modifiers::COMMAND | Modifiers::CTRL,
        ] {
            let ctx = Context::default();
            ctx.begin_pass(RawInput {
                events: vec![Event::ModifiersChanged(mods), Event::Copy],
                ..Default::default()
            });
            let mut dirty = false;
            handle(&ctx, &mut st, &mut sess, &mut ui, &mut dirty);
            let mut out = ctx.end_pass();
            assert!(out.platform_output.commands.iter().any(|cmd| {
                matches!(cmd, egui::OutputCommand::CopyText(text) if text == "READY")
            }));
            out.textures_delta.clear();
            assert!(!grid_text(sess.map.get_mut(&1).expect("pane")).contains("^C"));
        }
    }

    #[test]
    fn ime_preedit_latches_and_clears() {
        let Some((mut st, mut sess, mut ui)) = harness() else {
            return;
        };
        let ctx = Context::default();
        dispatch(
            &ctx,
            Modifiers::NONE,
            Event::Ime(ImeEvent::Preedit {
                text: "han".to_string(),
                active_range_chars: Some(0..3),
            }),
            &mut st,
            &mut sess,
            &mut ui,
        );
        assert_eq!(st.windows[0].ui.ime.as_deref(), Some("han"));
        // Empty preedit = composition ended (X11 convention).
        dispatch(
            &ctx,
            Modifiers::NONE,
            Event::Ime(ImeEvent::Preedit {
                text: String::new(),
                active_range_chars: None,
            }),
            &mut st,
            &mut sess,
            &mut ui,
        );
        assert_eq!(st.windows[0].ui.ime, None);
    }

    #[test]
    fn ime_commit_reaches_pty_as_raw_utf8() {
        let Some((mut st, mut sess, mut ui)) = harness() else {
            return;
        };
        let ctx = Context::default();
        {
            let Some(s) = sess.map.get_mut(&1) else {
                return;
            };
            assert!(wait_grid(s, "READY"), "session did not start echoing");
        }
        dispatch(
            &ctx,
            Modifiers::NONE,
            Event::Ime(ImeEvent::Commit("\u{6C49}\u{5B57}".to_string())),
            &mut st,
            &mut sess,
            &mut ui,
        );
        let Some(s) = sess.map.get_mut(&1) else {
            return;
        };
        // The commit bypasses the key encoder: raw UTF-8 bytes through
        // the pty come back as the two Han characters on the grid.
        assert!(
            wait_grid(s, "\u{6C49}\u{5B57}"),
            "ime commit bytes never echoed: {:?}",
            grid_text(s)
        );
    }

    #[test]
    fn ime_commit_clears_pending_preedit() {
        let Some((mut st, mut sess, mut ui)) = harness() else {
            return;
        };
        let ctx = Context::default();
        dispatch(
            &ctx,
            Modifiers::NONE,
            Event::Ime(ImeEvent::Preedit {
                text: "han".to_string(),
                active_range_chars: Some(0..3),
            }),
            &mut st,
            &mut sess,
            &mut ui,
        );
        assert!(st.windows[0].ui.ime.is_some());
        dispatch(
            &ctx,
            Modifiers::NONE,
            Event::Ime(ImeEvent::Commit("h".to_string())),
            &mut st,
            &mut sess,
            &mut ui,
        );
        assert_eq!(st.windows[0].ui.ime, None, "commit must clear preedit");
    }

    #[test]
    fn altgr_composed_text_reaches_pty_without_alt_escape() {
        let Some((mut st, mut sess, mut ui)) = harness() else {
            return;
        };
        let ctx = Context::default();
        {
            let Some(s) = sess.map.get_mut(&1) else {
                return;
            };
            assert!(wait_grid(s, "READY"), "session did not start echoing");
        }
        // AltGr+Q on German layout emits Key(Q, ALT) + Text("@") in the same batch.
        let input = RawInput {
            events: vec![
                Event::ModifiersChanged(Modifiers::ALT),
                Event::Key {
                    key: egui::Key::Q,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::ALT,
                },
                Event::Text("@".to_string()),
            ],
            ..Default::default()
        };
        ctx.begin_pass(input);
        let mut dirty = false;
        handle(&ctx, &mut st, &mut sess, &mut ui, &mut dirty);
        ctx.end_pass().textures_delta.clear();
        let Some(s) = sess.map.get_mut(&1) else {
            return;
        };
        assert!(wait_grid(s, "@"), "AltGr '@' must reach pty");
        assert!(!grid_text(s).contains("^[q"), "must not also send ESC+q");
    }
}
