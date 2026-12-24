//! Run/row data model and fused single-pass per-row horizontal RLE over `&[CellData]`.
//!
//! Eliminates the per-row `Vec<Option<Color32>>` intermediate buffer and on the
//! common narrow non-selected non-inverse fast path compares raw 4-byte
//! `Option<vt_pane::term::Color>` directly, converting `Color32` + opacity ONCE
//! per horizontal run instead of once per cell.

use egui::Color32;
use vt_pane::term::Color as VtColor;
use vt_pane::CellData;

use crate::render::colors::{to_c32, vt_rgb, with_opacity};

/// One merged background rectangle: grid origin, size in cells, and the
/// (already opacity-adjusted) fill. Data-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BgRun {
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    pub rows: u16,
    pub color: Color32,
}

/// A cell's OPAQUE effective background incl. selection precedence:
/// selected > inverse video (fg as bg) > explicit bg; None = the pane
/// default shows (mirrors the bg half of `colors::cell_colors`).
#[inline]
pub(super) fn cell_color(cd: &CellData, default_fg: Color32, sel: Color32) -> Option<Color32> {
    if cd.selected {
        Some(sel)
    } else if cd.inverse {
        Some(cd.fg.map(vt_rgb).map_or(default_fg, to_c32))
    } else {
        cd.bg.map(vt_rgb).map(to_c32)
    }
}

#[inline]
fn fill_from_vt(c: VtColor, opaque: bool, fill_alpha: f32) -> Color32 {
    let raw = to_c32(vt_rgb(c));
    if opaque {
        raw
    } else {
        with_opacity(raw, fill_alpha)
    }
}

#[inline]
fn cell_fill(
    cd: &CellData,
    default_fg_fill: Color32,
    sel_fill: Color32,
    opaque: bool,
    fill_alpha: f32,
) -> Option<Color32> {
    if cd.selected {
        Some(sel_fill)
    } else if cd.inverse {
        Some(match cd.fg {
            Some(fg) => fill_from_vt(fg, opaque, fill_alpha),
            None => default_fg_fill,
        })
    } else {
        cd.bg.map(|bg| fill_from_vt(bg, opaque, fill_alpha))
    }
}

#[inline]
fn push_col(
    run_start: &mut u16,
    run_color: &mut Option<Color32>,
    x: u16,
    c: Option<Color32>,
    emit: &mut impl FnMut(u16, u16, Color32),
) {
    if *run_color == c {
        return;
    }
    if let Some(prev) = *run_color {
        emit(*run_start, x, prev);
    }
    *run_color = c;
    *run_start = x;
}

/// Single-pass horizontal RLE directly over `&[CellData]`, invoking
/// `emit(start_col, end_col, color)` for each maximal non-default run.
///
/// Wide cells fill both columns; a wide tail's explicit override applies to its
/// column only; selection is glyph-atomic across wide pairs (either half
/// selected paints both columns `sel_fill`).
#[inline]
pub(crate) fn for_each_row_run(
    row: &[CellData],
    cols: u16,
    default_fg_fill: Color32,
    sel_fill: Color32,
    opaque: bool,
    fill_alpha: f32,
    mut emit: impl FnMut(u16, u16, Color32),
) {
    let n = cols as usize;
    let limit = n.min(row.len());
    let mut run_start: u16 = 0;
    let mut run_color: Option<Color32> = None;
    let mut fast_raw_bg: Option<VtColor> = None;
    let mut x = 0usize;
    while x < limit {
        let cd = &row[x];
        if !cd.wide && !cd.selected && !cd.inverse {
            match cd.bg {
                None => {
                    if let Some(prev) = run_color.take() {
                        emit(run_start, x as u16, prev);
                        fast_raw_bg = None;
                    }
                }
                Some(raw_bg) => {
                    if fast_raw_bg != Some(raw_bg) {
                        let c = fill_from_vt(raw_bg, opaque, fill_alpha);
                        push_col(&mut run_start, &mut run_color, x as u16, Some(c), &mut emit);
                        fast_raw_bg = Some(raw_bg);
                    }
                }
            }
            x += 1;
        } else if cd.wide && x + 1 < n {
            fast_raw_bg = None;
            let tail = row.get(x + 1);
            let sel_pair = cd.selected || tail.is_some_and(|t| t.selected);
            if sel_pair {
                push_col(
                    &mut run_start,
                    &mut run_color,
                    x as u16,
                    Some(sel_fill),
                    &mut emit,
                );
            } else {
                let head_c = cell_fill(cd, default_fg_fill, sel_fill, opaque, fill_alpha);
                let tail_c = tail
                    .and_then(|t| cell_fill(t, default_fg_fill, sel_fill, opaque, fill_alpha))
                    .or(head_c);
                push_col(&mut run_start, &mut run_color, x as u16, head_c, &mut emit);
                if tail_c != head_c {
                    push_col(
                        &mut run_start,
                        &mut run_color,
                        (x + 1) as u16,
                        tail_c,
                        &mut emit,
                    );
                }
            }
            x += 2;
        } else {
            fast_raw_bg = None;
            let c = cell_fill(cd, default_fg_fill, sel_fill, opaque, fill_alpha);
            push_col(&mut run_start, &mut run_color, x as u16, c, &mut emit);
            x += 1;
        }
    }
    if let Some(prev) = run_color {
        emit(run_start, x as u16, prev);
    }
}
