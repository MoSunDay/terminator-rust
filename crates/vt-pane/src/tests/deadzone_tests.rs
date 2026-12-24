//! Dead-zone clamping tests for clicks/drags outside the whole-cell grid.

use crate::mouse as vmouse;
use crate::task::{self, SessionOpts};

fn session(cols: u16, rows: u16) -> Option<task::Session> {
    match task::spawn_session(&SessionOpts::command(cols, rows, vec!["true".into()])) {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("skip: {e}");
            None
        }
    }
}

#[test]
fn drag_into_dead_zone_below_grid_selects_last_row() {
    let Some(mut s) = session(40, 5) else { return };
    s.term.vt_write(b"row0 row1 row2 row3 row4");
    vmouse::select_press(&mut s, 4.0, 4.0).expect("press");
    vmouse::select_drag(&mut s, 60.0, 190.0, false).expect("drag");
    vmouse::select_release(&mut s, 60.0, 190.0).expect("release");
    let text = vmouse::selection_text(&mut s).expect("text");
    assert!(text.contains("row4"), "clamped selection: {text:?}");
}

#[test]
fn press_beyond_grid_reports_last_cell() {
    let Some(mut s) = session(40, 5) else { return };
    s.term.vt_write(b"\x1b[?1000;1006h");
    let out = vmouse::encode_mouse(
        &mut s,
        libghostty_vt::mouse::Action::Press,
        Some(libghostty_vt::mouse::Button::Left),
        libghostty_vt::key::Mods::empty(),
        500.0,
        190.0,
        false,
    )
    .expect("encode");
    assert_eq!(out, b"\x1b[<0;40;5M");
}
