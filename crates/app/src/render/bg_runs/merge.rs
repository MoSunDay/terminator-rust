//! O(R_prev + R_cur) two-pointer interval-absorbing merge of row backgrounds
//! into maximal non-overlapping rectangles, fed directly by fused single-pass
//! horizontal RLE (`for_each_row_run`) with zero intermediate cell arrays.

use egui::Color32;
use vt_pane::Frame as VtFrame;

use super::row::for_each_row_run;
use super::BgRun;
use crate::render::colors::with_opacity;

/// One active previous-row interval available to absorb overlapping runs on the
/// current row. Maintained in strictly ascending `rem_x` order.
#[derive(Clone, Copy)]
struct PrevInterval {
    rem_x: u16,
    rem_end: u16,
    out_idx: usize,
    color: Color32,
}

/// Absorb one horizontal run `[s, e)` with color `c` on row `y` into `out` / `cur`,
/// advancing two-pointer cursor `si` across `prev`.
#[inline]
#[allow(clippy::too_many_arguments)]
fn absorb_run(
    out: &mut Vec<BgRun>,
    prev: &mut [PrevInterval],
    cur: &mut Vec<PrevInterval>,
    si: &mut usize,
    y: u16,
    s: u16,
    e: u16,
    c: Color32,
) {
    let mut pos = s;
    let plen = prev.len();
    while *si < plen && prev[*si].rem_end <= pos {
        *si += 1;
    }
    while *si < plen && prev[*si].rem_x < e {
        let pv = prev[*si];
        if pv.color != c {
            if pv.rem_end <= e {
                *si += 1;
                continue;
            }
            break;
        }
        let o0 = pv.rem_x.max(pos);
        let o1 = e.min(pv.rem_end);
        if o0 >= o1 {
            if pv.rem_end <= e {
                *si += 1;
                continue;
            }
            break;
        }
        if o0 > pos {
            let idx = out.len();
            out.push(BgRun {
                x: pos,
                y,
                cols: o0 - pos,
                rows: 1,
                color: c,
            });
            cur.push(PrevInterval {
                rem_x: pos,
                rem_end: o0,
                out_idx: idx,
                color: c,
            });
        }
        let (ext_idx, next_right) = split_extend(out, pv.out_idx, o0, o1, y, c);
        cur.push(PrevInterval {
            rem_x: o0,
            rem_end: o1,
            out_idx: ext_idx,
            color: c,
        });
        pos = o1;
        if o1 == pv.rem_end {
            *si += 1;
        } else {
            prev[*si].rem_x = o1;
            if let Some(new_idx) = next_right {
                prev[*si].out_idx = new_idx;
            }
            break;
        }
    }
    if pos < e {
        let idx = out.len();
        out.push(BgRun {
            x: pos,
            y,
            cols: e - pos,
            rows: 1,
            color: c,
        });
        cur.push(PrevInterval {
            rem_x: pos,
            rem_end: e,
            out_idx: idx,
            color: c,
        });
    }
}

/// Extend prev run `pi` downward over `[o0, o1)`. Returns `(extended_idx,
/// optional_new_right_remainder_idx)`.
#[inline]
fn split_extend(
    out: &mut Vec<BgRun>,
    pi: usize,
    o0: u16,
    o1: u16,
    y: u16,
    c: Color32,
) -> (usize, Option<usize>) {
    let r = out[pi];
    let p1 = r.x + r.cols;
    if r.x == o0 && p1 == o1 {
        out[pi].rows += 1;
        return (pi, None);
    }
    let mut right_idx = None;
    if r.x < o0 {
        out[pi].cols = o0 - r.x;
        if o1 < p1 {
            let idx = out.len();
            out.push(BgRun {
                x: o1,
                y: r.y,
                cols: p1 - o1,
                rows: r.rows,
                color: c,
            });
            right_idx = Some(idx);
        }
    } else {
        out[pi] = BgRun {
            x: o1,
            y: r.y,
            cols: p1 - o1,
            rows: r.rows,
            color: c,
        };
    }
    let ext_idx = out.len();
    out.push(BgRun {
        x: o0,
        y: r.y,
        cols: o1 - o0,
        rows: y - r.y + 1,
        color: c,
    });
    (ext_idx, right_idx)
}

/// Fold a frame's cell backgrounds into maximal non-overlapping rectangles with
/// uniform `fill_alpha` opacity. Streams directly from `&[CellData]` in a single
/// pass per row with zero intermediate cell arrays.
pub(crate) fn bg_runs(
    fr: &VtFrame,
    default_fg: Color32,
    sel_bg: Color32,
    fill_alpha: f32,
) -> Vec<BgRun> {
    let opaque = fill_alpha >= 1.0 - f32::EPSILON;
    let default_fg_fill = if opaque {
        default_fg
    } else {
        with_opacity(default_fg, fill_alpha)
    };
    let sel_fill = if opaque {
        sel_bg
    } else {
        with_opacity(sel_bg, fill_alpha)
    };

    let mut out: Vec<BgRun> = Vec::with_capacity(64);
    let mut prev: Vec<PrevInterval> = Vec::with_capacity(64);
    let mut cur: Vec<PrevInterval> = Vec::with_capacity(64);
    let mut row_runs: Vec<(u16, u16, Color32)> = Vec::with_capacity(64);
    let mut reserved = false;

    for y in 0..fr.rows {
        let Some(row) = fr.cells.get(y as usize) else {
            prev.clear();
            continue;
        };
        row_runs.clear();
        for_each_row_run(
            row,
            fr.cols,
            default_fg_fill,
            sel_fill,
            opaque,
            fill_alpha,
            |s, e, c| row_runs.push((s, e, c)),
        );
        if row_runs.is_empty() {
            prev.clear();
            continue;
        }
        if !reserved {
            let est = row_runs
                .len()
                .saturating_mul(usize::from(fr.rows))
                .min(4096);
            out.reserve(est);
            reserved = true;
        }
        cur.clear();
        if prev.is_empty() {
            for &(s, e, c) in &row_runs {
                let idx = out.len();
                out.push(BgRun {
                    x: s,
                    y,
                    cols: e - s,
                    rows: 1,
                    color: c,
                });
                cur.push(PrevInterval {
                    rem_x: s,
                    rem_end: e,
                    out_idx: idx,
                    color: c,
                });
            }
        } else {
            let mut si = 0usize;
            for &(s, e, c) in &row_runs {
                absorb_run(&mut out, &mut prev, &mut cur, &mut si, y, s, e, c);
            }
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    out
}
