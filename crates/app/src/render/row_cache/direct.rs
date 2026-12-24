//! Direct baked-quad row mesh emitter and in-place vertical mesh shifter.
//!
//! Optimistically emits one row directly into screen coordinates in a single
//! TLS borrow using a hoisted O(1) ASCII glyph table, reusing the slot's
//! existing `Mesh` buffer via `Arc::make_mut` so steady-state scrolling
//! performs zero heap allocations. Underline and strikethrough strokes emit
//! merged 4-vertex horizontal quads directly into the glyph mesh (no per-cell
//! `Tessellator`).

use std::sync::Arc;

use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{Color32, Context, Pos2, Rect, TextureId};

use super::mesh::BakeKey;
use crate::render::colors::{cell_colors, to_c32, vt_rgb};
use crate::render::grid::DrawArgs;
use crate::render::ink::{self, BakedGeom, BakedGlyph, CacheEpoch};

#[inline]
fn snap_pos(pos: Pos2, ppp: f32, round: bool) -> Pos2 {
    if round {
        Pos2::new((pos.x * ppp).round() / ppp, (pos.y * ppp).round() / ppp)
    } else {
        pos
    }
}

#[inline]
fn ensure_texture_mesh(dst: &mut Vec<Arc<Mesh>>, tex: TextureId, hint_cells: usize) -> &mut Mesh {
    let reuse = dst
        .last()
        .is_some_and(|m| m.texture_id == tex && Arc::strong_count(m) == 1);
    if !reuse {
        let mut m = Mesh::with_texture(tex);
        if dst.is_empty() {
            m.vertices.reserve(hint_cells * 4);
            m.indices.reserve(hint_cells * 6);
        }
        dst.push(Arc::new(m));
    }
    let last = dst.len() - 1;
    Arc::make_mut(&mut dst[last])
}

#[inline]
fn stamp_baked(
    dst: &mut Vec<Arc<Mesh>>,
    baked: &BakedGlyph,
    center_left: Pos2,
    fg: Color32,
    ppp: f32,
    round_text: bool,
    hint_cells: usize,
) {
    let raw_pos = Pos2::new(center_left.x, center_left.y - baked.size_y / 2.0);
    let pos = snap_pos(raw_pos, ppp, round_text);
    let mesh = ensure_texture_mesh(dst, baked.texture_id, hint_cells);
    let base = mesh.vertices.len() as u32;
    match &baked.geom {
        BakedGeom::Quad { verts, indices } => {
            let recolor = |v: Vertex| Vertex {
                pos: Pos2::new(v.pos.x + pos.x, v.pos.y + pos.y),
                uv: v.uv,
                color: if v.color == ink::TEMPLATE_COLOR {
                    fg
                } else {
                    v.color
                },
            };
            mesh.vertices.extend_from_slice(&[
                recolor(verts[0]),
                recolor(verts[1]),
                recolor(verts[2]),
                recolor(verts[3]),
            ]);
            mesh.indices.extend_from_slice(&[
                base + u32::from(indices[0]),
                base + u32::from(indices[1]),
                base + u32::from(indices[2]),
                base + u32::from(indices[3]),
                base + u32::from(indices[4]),
                base + u32::from(indices[5]),
            ]);
        }
        BakedGeom::Multi { vertices, indices } => {
            mesh.vertices.extend(vertices.iter().map(|v| Vertex {
                pos: Pos2::new(v.pos.x + pos.x, v.pos.y + pos.y),
                uv: v.uv,
                color: if v.color == ink::TEMPLATE_COLOR {
                    fg
                } else {
                    v.color
                },
            }));
            mesh.indices.extend(indices.iter().map(|&i| base + i));
        }
    }
}

#[derive(Clone, Copy)]
struct LineCtx {
    ppp: f32,
    round_rects: bool,
    row_bottom: f32,
    hint: usize,
}

#[inline]
fn stamp_hline(dst: &mut Vec<Arc<Mesh>>, x0: f32, x1: f32, y: f32, fg: Color32, lctx: LineCtx) {
    let (y0, y1) = if lctx.round_rects {
        let thick = 1.0_f32.max(1.0 / lctx.ppp);
        let top = (((y - 0.5) * lctx.ppp).round() / lctx.ppp).min(lctx.row_bottom - thick);
        (top, top + thick)
    } else {
        (y - 0.5, y + 0.5)
    };
    let mesh = ensure_texture_mesh(dst, TextureId::default(), lctx.hint);
    let base = mesh.vertices.len() as u32;
    mesh.vertices.extend_from_slice(&[
        Vertex {
            pos: Pos2::new(x0, y0),
            uv: WHITE_UV,
            color: fg,
        },
        Vertex {
            pos: Pos2::new(x1, y0),
            uv: WHITE_UV,
            color: fg,
        },
        Vertex {
            pos: Pos2::new(x1, y1),
            uv: WHITE_UV,
            color: fg,
        },
        Vertex {
            pos: Pos2::new(x0, y1),
            uv: WHITE_UV,
            color: fg,
        },
    ]);
    mesh.indices
        .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
}

#[derive(Clone, Copy)]
struct PendingLine {
    x0: f32,
    x1: f32,
    color: Color32,
}

#[inline]
fn push_line_run(
    run: &mut Option<PendingLine>,
    dst: &mut Vec<Arc<Mesh>>,
    x0: f32,
    x1: f32,
    y: f32,
    fg: Color32,
    lctx: LineCtx,
) {
    if let Some(prev) = run {
        if prev.color == fg && (prev.x1 - x0).abs() <= 0.01 {
            prev.x1 = x1;
            return;
        }
        stamp_hline(dst, prev.x0, prev.x1, y, prev.color, lctx);
    }
    *run = Some(PendingLine { x0, x1, color: fg });
}

#[inline]
fn flush_line_run(run: &mut Option<PendingLine>, dst: &mut Vec<Arc<Mesh>>, y: f32, lctx: LineCtx) {
    if let Some(prev) = run.take() {
        stamp_hline(dst, prev.x0, prev.x1, y, prev.color, lctx);
    }
}

fn reset_dst_in_place(dst: &mut Vec<Arc<Mesh>>) {
    if let Some(first) = dst.first_mut() {
        if let Some(m) = Arc::get_mut(first) {
            m.vertices.clear();
            m.indices.clear();
            m.texture_id = TextureId::default();
            dst.truncate(1);
            return;
        }
    }
    dst.clear();
}

/// Emit one row's ink layer directly into `dst` at screen coordinates for
/// `row_idx`, mutating any uniquely owned `Arc<Mesh>` in place with zero heap
/// allocations. Retries up to 4 times so a row mixing cached ASCII and
/// atlas-growing CJK glyphs always settles with all glyphs present.
#[allow(clippy::too_many_arguments)]
pub(super) fn bake_row_into(
    ctx: &Context,
    rect: Rect,
    row_idx: usize,
    hole: Option<u16>,
    ppp: f32,
    mut ep: CacheEpoch,
    mut bake: BakeKey,
    a: &DrawArgs<'_>,
    dst: &mut Vec<Arc<Mesh>>,
) -> (CacheEpoch, BakeKey) {
    let fr = a.fr;
    let cell = a.cell;
    let Some(row) = fr.cells.get(row_idx) else {
        dst.clear();
        return (ep, bake);
    };
    let bg_ink = to_c32(vt_rgb(fr.default_bg));
    let default_fg = to_c32(vt_rgb(fr.default_fg));
    let sel_opaque = to_c32(a.pal.selection_background);
    let round_text = bake.options.round_text_to_pixels;
    let hint = row.len();
    let row_top = rect.min.y + (row_idx as f32) * cell.h;
    let row_cy = row_top + cell.h * 0.5;
    let row_bottom = row_top + cell.h;
    let lctx = LineCtx {
        ppp,
        round_rects: bake.options.round_rects_to_pixels,
        row_bottom,
        hint,
    };
    let normal_sk = ink::style_key(a.font_size, false);

    reset_dst_in_place(dst);

    let mut misses: Vec<(&str, f32, bool)> = Vec::new();
    for attempt in 0..4 {
        if attempt > 0 {
            ep = ink::warm_baked(ctx, ep, &misses);
            bake.atlas_size = ctx.fonts(|f| f.font_image_size());
            misses.clear();
            reset_dst_in_place(dst);
        }

        let mut ul_run: Option<PendingLine> = None;
        let mut st_run: Option<PendingLine> = None;

        ink::with_baked_table(ep, |table| {
            let normal_ascii = ink::ascii_table(table, normal_sk);
            let mut skip_tail = false;
            for (x, cd) in row.iter().enumerate() {
                if skip_tail {
                    skip_tail = false;
                    continue;
                }
                let ux = x as u16;
                if ux >= fr.cols {
                    continue;
                }
                let span: u16 = if cd.wide { 2 } else { 1 };
                let ink_visible = !cd.invisible && (!cd.blink || a.blink_on) && hole != Some(ux);
                let has_glyph = ink_visible && !cd.text.is_empty() && cd.text != " ";
                let has_lines = ink_visible && (cd.underline || cd.strikethrough);
                if has_glyph || has_lines {
                    let x0 = rect.min.x + f32::from(ux) * cell.w;
                    let x1 = x0 + cell.w * f32::from(span);
                    // Fast path: skip bg color conversion when neither faint nor inverse.
                    let fg = if !cd.faint && !cd.inverse {
                        cd.fg.map_or(default_fg, |c| to_c32(vt_rgb(c)))
                    } else {
                        let (base_fg, explicit_bg) = cell_colors(cd, default_fg, bg_ink);
                        let ink_bg = if cd.selected {
                            sel_opaque
                        } else {
                            explicit_bg.unwrap_or(bg_ink)
                        };
                        if cd.faint {
                            crate::render::tokens::lerp_color(base_fg, ink_bg, 0.5)
                        } else {
                            base_fg
                        }
                    };

                    if has_glyph {
                        let text = cd.text.as_str();
                        let bytes = text.as_bytes();
                        let fast = if !cd.wide && !cd.italic && bytes.len() == 1 {
                            normal_ascii.and_then(|t| t.get(bytes[0]))
                        } else {
                            None
                        };
                        let found = match fast {
                            Some(hit) => Some(hit),
                            None => {
                                let sz = if cd.wide { cell.wide_size } else { a.font_size };
                                let sk = ink::style_key(sz, cd.italic);
                                ink::lookup_baked(table, sk, text)
                            }
                        };
                        match found {
                            Some(Some(baked)) if misses.is_empty() => {
                                if cd.bold {
                                    stamp_baked(
                                        dst,
                                        baked,
                                        Pos2::new(x0, row_cy),
                                        fg,
                                        ppp,
                                        round_text,
                                        hint,
                                    );
                                    stamp_baked(
                                        dst,
                                        baked,
                                        Pos2::new(x0 + 0.5, row_cy),
                                        fg,
                                        ppp,
                                        round_text,
                                        hint,
                                    );
                                } else {
                                    stamp_baked(
                                        dst,
                                        baked,
                                        Pos2::new(x0, row_cy),
                                        fg,
                                        ppp,
                                        round_text,
                                        hint,
                                    );
                                }
                            }
                            Some(_) => {}
                            None => {
                                let sz = if cd.wide { cell.wide_size } else { a.font_size };
                                misses.push((text, sz, cd.italic));
                            }
                        }
                    }

                    if misses.is_empty() {
                        if ink_visible && cd.underline {
                            push_line_run(&mut ul_run, dst, x0, x1, row_bottom, fg, lctx);
                        } else {
                            flush_line_run(&mut ul_run, dst, row_bottom, lctx);
                        }
                        if ink_visible && cd.strikethrough {
                            push_line_run(&mut st_run, dst, x0, x1, row_cy, fg, lctx);
                        } else {
                            flush_line_run(&mut st_run, dst, row_cy, lctx);
                        }
                    }
                } else if misses.is_empty() {
                    flush_line_run(&mut ul_run, dst, row_bottom, lctx);
                    flush_line_run(&mut st_run, dst, row_cy, lctx);
                }
                if cd.wide {
                    skip_tail = true;
                }
            }
            if misses.is_empty() {
                flush_line_run(&mut ul_run, dst, row_bottom, lctx);
                flush_line_run(&mut st_run, dst, row_cy, lctx);
            }
        });

        if misses.is_empty() {
            break;
        }
    }

    dst.retain(|m| !m.is_empty());
    (ep, bake)
}

/// Shift every vertex in `meshes` vertically by `dy` pixels in-place (COW via
/// `Arc::make_mut` when uniquely owned — zero allocations and zero index copies).
#[inline]
pub(super) fn shift_meshes_y_in_place(meshes: &mut [Arc<Mesh>], dy: f32) {
    if dy == 0.0 {
        return;
    }
    for slot in meshes.iter_mut() {
        let m = Arc::make_mut(slot);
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
