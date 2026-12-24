//! Direct axis-aligned rectangle mesh emitters for terminal backgrounds.
//!
//! Splits the background into two layers:
//! - static pane fill (`bake_pane_bg`): single feathered rect matching
//!   `epaint::Tessellator::tessellate_rect` vertex-for-vertex, rebuilt only on
//!   `StyleKey` change;
//! - per-row cell background runs (`bake_bg_row_into`): pixel-snapped
//!   unfeathered 4-vertex/6-index horizontal quads (seam-free between adjacent
//!   cells AND adjacent rows, with exact right/bottom pane-edge bleed) that
//!   rotate and Y-shift in-place on scroll in O(1) rebuilt rows per frame.

use std::sync::Arc;

use egui::epaint::{Mesh, Vertex};
use egui::{Color32, Pos2, Rect};

use super::mesh::BakeKey;
use crate::render::bg_runs;
use crate::render::colors::{to_c32, vt_rgb, with_opacity};
use crate::render::grid::DrawArgs;

#[inline]
fn snap_rect(r: Rect, ppp: f32, round: bool) -> Rect {
    if round {
        Rect::from_min_max(
            Pos2::new((r.min.x * ppp).round() / ppp, (r.min.y * ppp).round() / ppp),
            Pos2::new((r.max.x * ppp).round() / ppp, (r.max.y * ppp).round() / ppp),
        )
    } else {
        r
    }
}

#[inline]
fn push_rect(mesh: &mut Mesh, r: Rect, color: Color32, feathering: f32, ppp: f32, round: bool) {
    if color == Color32::TRANSPARENT || r.is_negative() {
        return;
    }
    let r = snap_rect(r, ppp, round);
    let uv = egui::epaint::WHITE_UV;
    if feathering > 0.0 {
        let d = 0.5 * feathering;
        let idx_inner = mesh.vertices.len() as u32;
        let idx_outer = idx_inner + 1;
        let corners = [
            (r.min.x, r.min.y, -d, -d),
            (r.max.x, r.min.y, d, -d),
            (r.max.x, r.max.y, d, d),
            (r.min.x, r.max.y, -d, d),
        ];
        for (x, y, nx, ny) in corners {
            mesh.vertices.push(Vertex {
                pos: Pos2::new(x - nx, y - ny),
                uv,
                color,
            });
            mesh.vertices.push(Vertex {
                pos: Pos2::new(x + nx, y + ny),
                uv,
                color: Color32::TRANSPARENT,
            });
        }
        mesh.indices.extend_from_slice(&[
            idx_inner + 2,
            idx_inner,
            idx_inner + 4,
            idx_inner + 4,
            idx_inner,
            idx_inner + 6,
            idx_inner,
            idx_inner + 6,
            idx_outer + 6,
            idx_outer + 6,
            idx_outer,
            idx_inner,
            idx_inner + 2,
            idx_inner,
            idx_outer,
            idx_outer,
            idx_outer + 2,
            idx_inner + 2,
            idx_inner + 4,
            idx_inner + 2,
            idx_outer + 2,
            idx_outer + 2,
            idx_outer + 4,
            idx_inner + 4,
            idx_inner + 6,
            idx_inner + 4,
            idx_outer + 4,
            idx_outer + 4,
            idx_outer + 6,
            idx_inner + 6,
        ]);
    } else {
        let base = mesh.vertices.len() as u32;
        mesh.vertices.extend_from_slice(&[
            Vertex {
                pos: r.left_top(),
                uv,
                color,
            },
            Vertex {
                pos: r.right_top(),
                uv,
                color,
            },
            Vertex {
                pos: r.right_bottom(),
                uv,
                color,
            },
            Vertex {
                pos: r.left_bottom(),
                uv,
                color,
            },
        ]);
        mesh.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
}

/// Emit ONLY the pane-level background fill rect (rebuilt only on `StyleKey` change).
pub(super) fn bake_pane_bg(
    rect: Rect,
    ppp: f32,
    bake: BakeKey,
    a: &DrawArgs<'_>,
) -> Option<Arc<Mesh>> {
    let bg = with_opacity(to_c32(vt_rgb(a.fr.default_bg)), a.fill_alpha);
    let feathering = if bake.options.feathering {
        bake.options.feathering_size_in_pixels / ppp
    } else {
        0.0
    };
    let mut mesh = Mesh::default();
    push_rect(
        &mut mesh,
        rect,
        bg,
        feathering,
        ppp,
        bake.options.round_rects_to_pixels,
    );
    if mesh.is_empty() {
        None
    } else {
        Some(Arc::new(mesh))
    }
}

/// Emit one row's merged cell-background runs directly into `slot` (reusing the
/// existing `Mesh` buffer when uniquely owned) via single-pass horizontal RLE
/// with zero intermediate cell arrays. Returns `true` if at least one quad was emitted.
#[allow(clippy::too_many_arguments)]
pub(super) fn bake_bg_row_into(
    rect: Rect,
    row_idx: usize,
    bleed_bottom: bool,
    ppp: f32,
    round_rects: bool,
    a: &DrawArgs<'_>,
    slot: &mut Option<Arc<Mesh>>,
) -> bool {
    let fr = a.fr;
    let Some(row) = fr.cells.get(row_idx) else {
        return false;
    };
    let cols = fr.cols;
    let opaque = a.fill_alpha >= 1.0 - f32::EPSILON;
    let default_fg = to_c32(vt_rgb(fr.default_fg));
    let sel_opaque = to_c32(a.pal.selection_background);
    let default_fg_fill = if opaque {
        default_fg
    } else {
        with_opacity(default_fg, a.fill_alpha)
    };
    let sel_fill = if opaque {
        sel_opaque
    } else {
        with_opacity(sel_opaque, a.fill_alpha)
    };

    let cell = a.cell;
    let y0 = rect.min.y + (row_idx as f32) * cell.h;
    let y1 = if bleed_bottom {
        (y0 + cell.h).max(rect.bottom())
    } else {
        y0 + cell.h
    };
    let mut prepared = false;
    let mut emitted = false;
    bg_runs::for_each_row_run(
        row,
        cols,
        default_fg_fill,
        sel_fill,
        opaque,
        a.fill_alpha,
        |start, end, color| {
            if !prepared {
                let reusable = slot.as_ref().is_some_and(|arc| Arc::strong_count(arc) == 1);
                if !reusable {
                    *slot = Some(Arc::new(Mesh::default()));
                }
                if let Some(arc) = slot.as_mut() {
                    let m = Arc::make_mut(arc);
                    m.vertices.clear();
                    m.indices.clear();
                }
                prepared = true;
            }
            if let Some(arc) = slot.as_mut() {
                let mesh = Arc::make_mut(arc);
                let x0 = rect.min.x + f32::from(start) * cell.w;
                let x1 = if end == cols {
                    (rect.min.x + f32::from(end) * cell.w).max(rect.right())
                } else {
                    rect.min.x + f32::from(end) * cell.w
                };
                let r = Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1));
                push_rect(mesh, r, color, 0.0, ppp, round_rects);
                emitted |= !mesh.is_empty();
            }
        },
    );
    emitted
}

/// Shift every vertex in a cached per-row bg mesh vertically by `dy` in-place.
#[inline]
pub(super) fn shift_bg_mesh_y(slot: &mut Option<Arc<Mesh>>, dy: f32) {
    if dy == 0.0 {
        return;
    }
    if let Some(arc) = slot {
        let m = Arc::make_mut(arc);
        let mut chunks = m.vertices.chunks_exact_mut(4);
        for c in &mut chunks {
            c[0].pos.y += dy;
            c[1].pos.y += dy;
            c[2].pos.y += dy;
            c[3].pos.y += dy;
        }
        for v in chunks.into_remainder() {
            v.pos.y += dy;
        }
    }
}
