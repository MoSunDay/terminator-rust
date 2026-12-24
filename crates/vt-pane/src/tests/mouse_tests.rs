//! Mouse reporting, wheel routing and selection gesture tests.

use crate::mouse::{self as vmouse, WheelRoute};
use crate::task::{self, SessionOpts};
use libghostty_vt::key::Mods as GMods;
use libghostty_vt::mouse;

fn session() -> Option<task::Session> {
    let opts = SessionOpts::command(80, 24, vec!["true".to_string()]);
    match task::spawn_session(&opts) {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("skip: {e}");
            None
        }
    }
}

#[test]
fn sgr_press_release_bytes() {
    let Some(mut s) = session() else { return };
    s.term.vt_write(b"\x1b[?1000;1006h");
    assert!(vmouse::is_mouse_tracking(&s));
    let press = vmouse::encode_mouse(
        &mut s,
        mouse::Action::Press,
        Some(mouse::Button::Left),
        GMods::empty(),
        30.0,
        112.0,
        false,
    )
    .expect("encode");
    assert_eq!(press, b"\x1b[<0;4;8M");
    let release = vmouse::encode_mouse(
        &mut s,
        mouse::Action::Release,
        Some(mouse::Button::Left),
        GMods::empty(),
        30.0,
        112.0,
        true,
    )
    .expect("encode");
    assert_eq!(release, b"\x1b[<0;4;8m");
}

#[test]
fn normal_mode_reports_no_motion() {
    let Some(mut s) = session() else { return };
    s.term.vt_write(b"\x1b[?1000;1006h");
    let out = vmouse::encode_mouse(
        &mut s,
        mouse::Action::Motion,
        Some(mouse::Button::Left),
        GMods::empty(),
        30.0,
        112.0,
        true,
    )
    .expect("encode");
    assert!(out.is_empty());
}

#[test]
fn button_motion_mode_dedups_per_cell() {
    let Some(mut s) = session() else { return };
    s.term.vt_write(b"\x1b[?1002;1006h");
    let a = vmouse::encode_mouse(
        &mut s,
        mouse::Action::Motion,
        Some(mouse::Button::Left),
        GMods::empty(),
        30.0,
        112.0,
        true,
    )
    .expect("encode");
    assert_eq!(a, b"\x1b[<32;4;8M");
    let dup = vmouse::encode_mouse(
        &mut s,
        mouse::Action::Motion,
        Some(mouse::Button::Left),
        GMods::empty(),
        31.0,
        118.0,
        true,
    )
    .expect("encode");
    assert!(dup.is_empty());
    let moved = vmouse::encode_mouse(
        &mut s,
        mouse::Action::Motion,
        Some(mouse::Button::Left),
        GMods::empty(),
        40.0,
        112.0,
        true,
    )
    .expect("encode");
    assert_eq!(moved, b"\x1b[<32;6;8M");
}

#[test]
fn right_button_drag_reports_its_button() {
    let Some(mut s) = session() else { return };
    s.term.vt_write(b"\x1b[?1002;1006h");
    assert!(vmouse::is_mouse_tracking(&s));
    let press = vmouse::encode_mouse(
        &mut s,
        mouse::Action::Press,
        Some(mouse::Button::Right),
        GMods::empty(),
        30.0,
        112.0,
        false,
    )
    .expect("encode");
    assert_eq!(press, b"\x1b[<2;4;8M");
    let drag = vmouse::encode_mouse(
        &mut s,
        mouse::Action::Motion,
        Some(mouse::Button::Right),
        GMods::empty(),
        38.0,
        128.0,
        true,
    )
    .expect("encode");
    assert_eq!(drag, b"\x1b[<34;5;9M");
    let release = vmouse::encode_mouse(
        &mut s,
        mouse::Action::Release,
        Some(mouse::Button::Right),
        GMods::empty(),
        30.0,
        112.0,
        true,
    )
    .expect("encode");
    assert_eq!(release, b"\x1b[<2;4;8m");
}

#[test]
fn tracking_format_change_resyncs_encoder() {
    let Some(mut s) = session() else { return };
    s.term.vt_write(b"\x1b[?1002h");
    let legacy = vmouse::encode_mouse(
        &mut s,
        mouse::Action::Press,
        Some(mouse::Button::Left),
        GMods::empty(),
        30.0,
        112.0,
        false,
    )
    .expect("encode");
    assert_eq!(legacy, b"\x1b[M $(");
    s.term.vt_write(b"\x1b[?1006h");
    let sgr = vmouse::encode_mouse(
        &mut s,
        mouse::Action::Press,
        Some(mouse::Button::Left),
        GMods::empty(),
        30.0,
        112.0,
        false,
    )
    .expect("encode");
    assert_eq!(sgr, b"\x1b[<0;4;8M");
}

#[test]
fn tracking_kind_change_resyncs_encoder() {
    let Some(mut s) = session() else { return };
    s.term.vt_write(b"\x1b[?1000;1006h");
    let none = vmouse::encode_mouse(
        &mut s,
        mouse::Action::Motion,
        Some(mouse::Button::Left),
        GMods::empty(),
        30.0,
        112.0,
        true,
    )
    .expect("encode");
    assert!(none.is_empty());
    s.term.vt_write(b"\x1b[?1002h");
    let motion = vmouse::encode_mouse(
        &mut s,
        mouse::Action::Motion,
        Some(mouse::Button::Left),
        GMods::empty(),
        30.0,
        128.0,
        true,
    )
    .expect("encode");
    assert_eq!(motion, b"\x1b[<32;4;9M");
}

#[test]
fn wheel_routing_rules() {
    assert_eq!(vmouse::wheel_route(true, false, false), WheelRoute::Report);
    assert_eq!(vmouse::wheel_route(true, true, false), WheelRoute::Viewport);
    assert_eq!(vmouse::wheel_route(false, false, true), WheelRoute::Arrows);
    assert_eq!(
        vmouse::wheel_route(false, false, false),
        WheelRoute::Viewport
    );
    assert_eq!(vmouse::wheel_route(false, true, true), WheelRoute::Viewport);
}

#[test]
fn wheel_helpers_direction_and_scale() {
    assert_eq!(
        vmouse::wheel_arrows(1.0),
        Some((libghostty_vt::key::Key::ArrowUp, vmouse::WHEEL_STEP_LINES))
    );
    assert_eq!(
        vmouse::wheel_arrows(-2.0),
        Some((
            libghostty_vt::key::Key::ArrowDown,
            2 * vmouse::WHEEL_STEP_LINES
        ))
    );
    assert_eq!(vmouse::wheel_arrows(0.0), None);
    assert_eq!(
        vmouse::wheel_delta(1.0),
        Some(-(vmouse::WHEEL_STEP_LINES as isize))
    );
    assert_eq!(
        vmouse::wheel_delta(-1.0),
        Some(vmouse::WHEEL_STEP_LINES as isize)
    );
    // Non-finite and zero deltas must be safe no-ops; huge deltas clamp.
    assert_eq!(vmouse::wheel_arrows(f32::NAN), None);
    assert_eq!(vmouse::wheel_arrows(f32::INFINITY), None);
    assert_eq!(vmouse::wheel_arrows(f32::NEG_INFINITY), None);
    assert_eq!(vmouse::wheel_delta(0.0), None);
    assert_eq!(vmouse::wheel_delta(f32::NAN), None);
    assert_eq!(vmouse::wheel_delta(f32::INFINITY), None);
    assert_eq!(
        vmouse::wheel_delta(1e9),
        Some(-(100 * vmouse::WHEEL_STEP_LINES as isize))
    );
}

#[test]
fn alt_screen_wheel_sends_arrow_keys() {
    let Some(mut s) = session() else { return };
    s.term.vt_write(b"\x1b[?1049h");
    assert!(vmouse::alt_screen(&s));
    vmouse::send_wheel(&mut s, 1.0, GMods::empty(), 10.0, 10.0, false).expect("wheel");
}

#[test]
fn selection_drag_and_copy_text() {
    let opts = SessionOpts::command(
        40,
        5,
        vec!["printf".to_string(), "hello mouse world".to_string()],
    );
    let mut s = match task::spawn_session(&opts) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("skip: {e}");
            return;
        }
    };
    for _ in 0..100 {
        let _ = task::pump(&mut s);
        if let Ok(f) = task::frame(&mut s) {
            if f.cells[0].iter().any(|c| c.text == "h") {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    vmouse::select_press(&mut s, 6.0 * 8.0, 0.0).expect("press");
    vmouse::select_drag(&mut s, 11.0 * 8.0, 0.0, false).expect("drag");
    vmouse::select_release(&mut s, 11.0 * 8.0, 0.0).expect("release");
    let text = vmouse::selection_text(&mut s).expect("text");
    assert!(text.contains("mouse"), "selection: {text:?}");
    assert!(!text.contains("hello"), "selection: {text:?}");
    assert!(!text.contains("world"), "selection: {text:?}");
    let f = task::frame(&mut s).expect("frame");
    let sel: Vec<bool> = f.cells[0].iter().map(|c| c.selected).collect();
    assert!(sel[6..11].iter().any(|v| *v), "flags: {sel:?}");
    assert!(!sel[..3].iter().any(|v| *v), "flags: {sel:?}");
    vmouse::select_press(&mut s, 20.0 * 8.0, 0.0).expect("press");
    assert_eq!(vmouse::selection_text(&mut s).expect("text"), "");
}

#[test]
fn full_row_selection_with_scrollback_copies_everything() {
    let cols = 133u16;
    let rows = 36u16;
    let line: String = format!("045{}", "EdgeSelectZq3".repeat(11));
    let line: String = line.chars().take(cols as usize).collect();
    let dir = std::env::temp_dir().join("edge-sel-test");
    std::fs::create_dir_all(&dir).expect("dir");
    let path_arg = dir.join("pat").display().to_string();
    std::fs::write(
        dir.join("pat"),
        format!("{}\n", vec![line.as_str(); 80].join("\n")),
    )
    .expect("pat file");
    let opts = SessionOpts::local_shell(80, 24);
    let mut s = match task::spawn_session(&opts) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("skip: {e}");
            return;
        }
    };
    std::thread::sleep(std::time::Duration::from_millis(500));
    task::resize(&mut s, cols, rows, 9, 20).expect("resize");
    let cmd = format!("cat {}\n", path_arg);
    task::write(&s, cmd.as_bytes()).expect("write");
    for _ in 0..200 {
        let _ = task::pump(&mut s);
        if let Ok(f) = task::frame(&mut s) {
            if f.cells[0].iter().any(|c| c.text == "4") {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let (x0, x1) = (1.0 * 9.0, (cols as f32 - 1.0) * 9.0);
    vmouse::select_press(&mut s, x0, 0.0).expect("press");
    vmouse::select_drag(&mut s, x1, 0.0, false).expect("drag");
    vmouse::select_release(&mut s, x1, 0.0).expect("release");
    let text = vmouse::selection_text(&mut s).expect("text");
    assert!(
        text.contains("EdgeSelectZq3") && text.len() >= 130,
        "truncated selection: {text:?}"
    );
}

#[test]
fn double_click_selects_word() {
    let opts = SessionOpts::command(
        40,
        5,
        vec!["printf".to_string(), "alpha beta gamma".to_string()],
    );
    let mut s = match task::spawn_session(&opts) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("skip: {e}");
            return;
        }
    };
    for _ in 0..100 {
        let _ = task::pump(&mut s);
        if let Ok(f) = task::frame(&mut s) {
            if f.cells[0].iter().any(|c| c.text == "a") {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let (x, y) = (7.0 * 8.0, 0.0);
    vmouse::select_press(&mut s, x, y).expect("press");
    vmouse::select_press(&mut s, x, y).expect("press 2");
    vmouse::select_release(&mut s, x, y).expect("release");
    let text = vmouse::selection_text(&mut s).expect("text");
    assert_eq!(text.trim(), "beta", "word selection: {text:?}");
}
