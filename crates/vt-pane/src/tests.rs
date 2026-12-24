//! Headless acceptance tests: feed VT data, assert on the plain-data grid.

use crate::term::{snapshot_frame, Color};
use libghostty_vt::render::{CellIterator, RenderState, RowIterator};
use libghostty_vt::Terminal;

mod deadzone_tests;
mod mouse_tests;
mod pty_tests;
mod selection_rows;
mod snapshot_policy;

pub(super) fn frame_of(feeder: impl FnOnce(&mut Terminal<'static, 'static>)) -> crate::term::Frame {
    let mut term = Terminal::new(20, 4).expect("terminal");
    feeder(&mut term);
    let mut rs = RenderState::new().expect("render state");
    let mut ri = RowIterator::new().expect("row iterator");
    let mut ci = CellIterator::new().expect("cell iterator");
    snapshot_frame(&mut term, &mut rs, &mut ri, &mut ci).expect("frame")
}

pub(super) fn row_text(frame: &crate::term::Frame, y: usize) -> String {
    frame.cells[y]
        .iter()
        .map(|c| c.text.as_str())
        .collect::<String>()
}

#[test]
fn plain_text_lands_in_grid() {
    let frame = frame_of(|t| t.vt_write(b"hello\r\nworld"));
    assert_eq!(row_text(&frame, 0), "hello");
    assert_eq!(row_text(&frame, 1), "world");
    assert_eq!(frame.cursor.x, 5);
    assert_eq!(frame.cursor.y, 1);
}

#[test]
fn sgr_colors_and_flags_resolve() {
    let frame = frame_of(|t| {
        t.vt_write(b"\x1b[1;32mgreen-bold\x1b[0m \x1b[38;2;255;128;0morange\x1b[0m");
    });
    assert_eq!(row_text(&frame, 0), "green-bold orange");
    let green = &frame.cells[0][0];
    assert!(green.bold);
    let g = green.fg.expect("palette green");
    assert!(g.g >= g.r && g.g > g.b, "expected greenish, got {g:?}");
    let orange = &frame.cells[0][11];
    assert_eq!(
        orange.fg,
        Some(Color {
            r: 255,
            g: 128,
            b: 0
        })
    );
    // Reset cell: no explicit color.
    let reset_space = &frame.cells[0][10];
    assert_eq!(reset_space.fg, None);
}

#[test]
fn osc_default_colors_reach_render_snapshot() {
    let frame = frame_of(|t| {
        t.vt_write(b"\x1b]10;#123456\x07\x1b]11;#abcdef\x07plain");
    });
    assert_eq!(
        frame.default_fg,
        Color {
            r: 18,
            g: 52,
            b: 86
        }
    );
    assert_eq!(
        frame.default_bg,
        Color {
            r: 171,
            g: 205,
            b: 239
        }
    );
    assert_eq!(frame.cells[0][0].fg, None);
}

#[test]
fn sgr_visual_flags_survive_snapshot() {
    let frame = frame_of(|t| {
        t.vt_write(b"\x1b[1;2;3;5;8;9mstyled\x1b[0mplain");
    });
    let styled = &frame.cells[0][0];
    assert!(styled.bold);
    assert!(styled.faint);
    assert!(styled.italic);
    assert!(styled.blink);
    assert!(styled.invisible);
    assert!(styled.strikethrough);
    let plain = &frame.cells[0][6];
    assert!(!plain.bold && !plain.faint && !plain.blink);
    assert!(!plain.invisible && !plain.strikethrough);
}

#[test]
fn inverse_video_swaps_rendering_hint() {
    let frame = frame_of(|t| t.vt_write(b"\x1b[7minv\x1b[27m"));
    assert!(frame.cells[0][0].inverse);
    assert!(!frame.cells[0][3].inverse);
}

#[test]
fn cursor_movement_and_clear() {
    let frame = frame_of(|t| {
        t.vt_write(b"abcdef");
        t.vt_write(b"\x1b[3D"); // left 3
        t.vt_write(b"XY"); // overwrite "de"
        t.vt_write(b"\x1b[2J"); // clear screen (cursor stays)
    });
    assert_eq!(row_text(&frame, 0), "");
    assert_eq!(frame.cursor.x, 5);
}

#[test]
fn ls_style_directory_listing_renders() {
    // Emulates `ls --color` output: colored names in columns.
    let frame = frame_of(|t| {
        t.vt_write(b"\x1b[01;34mcrates\x1b[0m  \x1b[32massets\x1b[0m\r\n");
        t.vt_write(b"\x1b[32mscripts\x1b[0m");
    });
    let first = row_text(&frame, 0);
    assert!(first.contains("crates"));
    assert!(first.contains("assets"));
    assert!(row_text(&frame, 1).contains("scripts"));
    assert!(frame.cells[0][0].bold, "dir entries are bold in ls --color");
}

#[test]
fn cjk_wide_cells_flagged_with_spacer_tails() {
    // "\u{6C49}a\u{5B57}" = Han, 'a', Han: each Han cell is wide and
    // followed by an empty spacer tail cell.
    let frame = frame_of(|t| t.vt_write("\u{6C49}a\u{5B57}".as_bytes()));
    let row = &frame.cells[0];
    assert_eq!(row[0].text, "\u{6C49}");
    assert!(row[0].wide);
    assert_eq!(row[1].text, "");
    assert!(!row[1].wide);
    assert_eq!(row[2].text, "a");
    assert!(!row[2].wide);
    assert_eq!(row[3].text, "\u{5B57}");
    assert!(row[3].wide);
    assert_eq!(row[4].text, "");
    assert!(!row[4].wide);
    assert_eq!(frame.cursor.x, 5, "wide cells advance the cursor by two");
}
