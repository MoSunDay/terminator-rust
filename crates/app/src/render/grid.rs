//! Terminal Frame -> egui painter grid drawing.

use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Stroke, Vec2};
use theme::Palette;
use vt_pane::Frame as VtFrame;

use crate::render::bg_runs;
use crate::render::colors::{cell_colors, to_c32, vt_rgb, with_opacity};
use crate::state::CellSize;

/// Measure the monospace cell metrics from egui fonts.
pub fn measure_cells(ctx: &egui::Context, font_size: f32) -> CellSize {
    let ppp = ctx.pixels_per_point();
    // Single-slot memo keyed on the two runtime inputs: fonts are
    // installed once at startup (main.rs) before any pass, so the probe
    // is a pure function of (font_size, pixels_per_point) for the life
    // of the process. The probe pays a full fallback-chain galley build
    // (`layout_no_wrap` on a Han glyph) - it used to run once per
    // window pass.
    thread_local! {
        static LAST: std::cell::RefCell<Option<((f32, f32), CellSize)>> =
            const { std::cell::RefCell::new(None) };
    }
    if let Some(c) = LAST.with(|l| {
        l.borrow()
            .filter(|((fs, p), _)| *fs == font_size && *p == ppp)
            .map(|(_, c)| c)
    }) {
        return c;
    }
    let font = FontId::monospace(font_size);
    let (w, h, wide_advance) = ctx.fonts_mut(|f| {
        let (w, h) = (f.glyph_width(&font, 'M'), f.row_height(&font));
        // Fullwidth probe through the same family fallback chain: with
        // the embedded CJK font installed this resolves to a Han glyph.
        let wide = f
            .layout_no_wrap("\u{6C49}".to_owned(), font.clone(), Color32::WHITE)
            .rect
            .width();
        (w, h, wide)
    });
    let w = w.max(4.0);
    let h = h.max(6.0);
    // A fractional cell pitch (Maple 0.6em advance = 8.4pt at font 14)
    // puts every column at a cycling subpixel phase (0,.4,.8,.2,.6,...):
    // glyphs rasterize unhinted at those offsets, so ink goes soft and
    // apparent letter spacing wobbles per column at pixels_per_point 1.0.
    // Quantize the PITCH to whole device pixels; the glyph size itself
    // stays untouched (hinting/acl rounds it independently).
    let w = (w * ppp).round().max(1.0) / ppp;
    let h = (h * ppp).round().max(1.0) / ppp;
    // A wide cell must span exactly two narrow cells: derive the paint
    // size by scaling the probe advance to the SNAPPED 2*w. Degenerate
    // measurements (no CJK glyph found, zero advance) fall back to a
    // sane 1.2x.
    let scale = if wide_advance > f32::EPSILON {
        2.0 * w / wide_advance
    } else {
        0.0
    };
    let wide_size = if scale.is_finite() && (0.8..=1.8).contains(&scale) {
        font_size * scale
    } else {
        font_size * 1.2
    };
    let cell = CellSize {
        w,
        h,
        wide_size,
        w_px: (w * ppp).round().max(1.0) as u32,
        h_px: (h * ppp).round().max(1.0) as u32,
    };
    LAST.with(|l| *l.borrow_mut() = Some(((font_size, ppp), cell)));
    cell
}

/// layout_tree::Rect -> egui::Rect.
pub fn egui_rect(r: layout_tree::Rect) -> Rect {
    Rect::from_min_size(Pos2::new(r.x, r.y), Vec2::new(r.w, r.h))
}

/// egui::Rect -> layout_tree::Rect.
pub fn lt_rect(r: Rect) -> layout_tree::Rect {
    layout_tree::Rect {
        x: r.min.x,
        y: r.min.y,
        w: r.width(),
        h: r.height(),
    }
}

fn cell_rect(origin: Rect, x: u16, y: u16, cell: CellSize, span: u16) -> Rect {
    Rect::from_min_size(
        Pos2::new(
            origin.min.x + f32::from(x) * cell.w,
            origin.min.y + f32::from(y) * cell.h,
        ),
        Vec2::new(cell.w * f32::from(span), cell.h),
    )
}

/// Bundled arguments of [`draw_frame`] (keeps the call sites readable).
pub struct DrawArgs<'a> {
    pub fr: &'a VtFrame,
    pub pal: &'a Palette,
    pub cell: CellSize,
    pub font_size: f32,
    /// Cursor visibility alpha (0 = hidden, 1 = solid block).
    pub cursor_alpha: f32,
    /// Text blink phase, shared by focused and unfocused panes.
    pub blink_on: bool,
    /// Pane fill alpha: `pane_bg_alpha(settings.transparency,
    /// settings.opacity)` (pane bg + cell bgs), computed by the caller.
    pub fill_alpha: f32,
}

/// Draw one terminal snapshot into `rect` (see [`frame_shapes`] for the
/// shape order): a thin paint-only wrapper over the shape builder.
pub fn draw_frame(painter: &Painter, rect: Rect, a: &DrawArgs<'_>) {
    painter.extend(frame_shapes(painter.ctx(), rect, a).iter().cloned());
}

/// Build one terminal snapshot's egui shapes for `rect`.
///
/// Background first (pane effective bg), then the cell backgrounds as
/// MERGED same-color runs (see [`crate::render::bg_runs`]: one feathered
/// edge per region instead of a per-cell seam lattice), the cursor
/// block, text, and underlines. Wide cells span two columns and the
/// trailing empty cell after them is skipped (per row: a row-final wide
/// cell must not eat the next row's first cell).
///
/// The cursor cell's grid position whenever the cell exists (cursor
/// visible, in bounds), REGARDLESS of the blink alpha: the row cache
/// always leaves this cell's ink to the overlay, so the alpha (blink
/// edges) never moves the hole and never rebuilds a row.
pub fn cursor_cell(fr: &VtFrame) -> Option<(u16, u16)> {
    if fr.cursor.visible && fr.cursor.x < fr.cols && fr.cursor.y < fr.rows {
        Some((fr.cursor.x, fr.cursor.y))
    } else {
        None
    }
}

/// Where the cursor BLOCK paints this frame, if anywhere (alpha above
/// the visibility floor): the on/off decision inside the overlay.
pub fn cursor_at(fr: &VtFrame, cursor_alpha: f32) -> Option<(u16, u16)> {
    if cursor_alpha > 0.02 && fr.cursor.visible && fr.cursor.x < fr.cols && fr.cursor.y < fr.rows {
        Some((fr.cursor.x, fr.cursor.y))
    } else {
        None
    }
}

/// The pane's background layer: the effective pane fill plus the cell
/// backgrounds as MERGED maximal rectangles (see [`crate::render::bg_runs`]:
/// one feathered edge per region instead of a per-cell seam lattice).
/// Cursor-free by construction, so a blink edge or cursor move never
/// re-runs this walk. Keyed pane-level on the frame generation.
pub(crate) fn bg_shapes(rect: Rect, a: &DrawArgs<'_>) -> Vec<egui::Shape> {
    let fr = a.fr;
    let bg = with_opacity(to_c32(vt_rgb(fr.default_bg)), a.fill_alpha);
    let default_fg = to_c32(vt_rgb(fr.default_fg));
    let sel_opaque = to_c32(a.pal.selection_background);
    let mut out: Vec<egui::Shape> = Vec::with_capacity(8);
    out.push(egui::Shape::rect_filled(rect, 0.0, bg));
    for run in bg_runs::bg_runs(fr, default_fg, sel_opaque, a.fill_alpha) {
        out.push(egui::Shape::rect_filled(
            bg_runs::run_rect(rect, &run, a.cell, fr.cols, fr.rows),
            0.0,
            run.color,
        ));
    }
    out
}

/// One row's ink layer: glyphs (bold adds a second half-point offset
/// pass), underline and strikethrough. `hole == Some(x)` skips the
/// cursor cell's ink entirely - the per-frame overlay owns that cell so
/// the cursor can move and blink without rebuilding the row.
///
/// Wide cells span two columns and the trailing empty cell after them is
/// skipped (per row: a row-final wide cell must not eat the next row's
/// first cell).
pub(crate) fn row_shapes(
    ctx: &egui::Context,
    rect: Rect,
    y: usize,
    hole: Option<u16>,
    a: &DrawArgs<'_>,
) -> Vec<egui::Shape> {
    let fr = a.fr;
    let cell = a.cell;
    // Cursor-block glyph ink uses the bg COLOR at full alpha: on glass the
    // semi-transparent fill would render the glyph invisible.
    let bg = with_opacity(to_c32(vt_rgb(fr.default_bg)), a.fill_alpha);
    let bg_ink = Color32::from_rgb(bg.r(), bg.g(), bg.b());
    let default_fg = to_c32(vt_rgb(fr.default_fg));
    let sel_opaque = to_c32(a.pal.selection_background);
    let Some(row) = fr.cells.get(y) else {
        return Vec::new();
    };
    let mut out: Vec<egui::Shape> = Vec::with_capacity(row.len());
    let ink_epoch = super::ink::epoch(ctx);
    let mut skip_tail = false;
    for (x, cd) in row.iter().enumerate() {
        if skip_tail {
            // The tail of a wide pair: no glyph of its own (its
            // background, if any, is covered by the merged runs).
            skip_tail = false;
            continue;
        }
        let (ux, uy) = (x as u16, y as u16);
        if ux >= fr.cols || uy >= fr.rows {
            continue;
        }
        let span: u16 = if cd.wide { 2 } else { 1 };
        let r = cell_rect(rect, ux, uy, cell, span);
        let (base_fg, explicit_bg) = cell_colors(cd, default_fg, bg_ink);
        let ink_bg = if cd.selected {
            sel_opaque
        } else {
            explicit_bg.unwrap_or(bg_ink)
        };
        let fg = if cd.faint {
            crate::render::tokens::lerp_color(base_fg, ink_bg, 0.5)
        } else {
            base_fg
        };
        let ink_visible = !cd.invisible && (!cd.blink || a.blink_on) && hole != Some(ux);
        if ink_visible && !cd.text.is_empty() && cd.text != " " {
            // Wide cells paint at the scaled size so the glyph fills
            // exactly the two-cell span; narrow cells are unchanged.
            let cell_size = if cd.wide { cell.wide_size } else { a.font_size };
            if let Some(galley) =
                super::ink::galley(ctx, ink_epoch, cd.text.as_str(), cell_size, cd.italic)
            {
                let cy = r.center().y;
                if cd.bold {
                    out.push(super::ink::shape_from_galley(
                        Pos2::new(r.min.x, cy),
                        galley.clone(),
                        fg,
                    ));
                    out.push(super::ink::shape_from_galley(
                        Pos2::new(r.min.x + 0.5, cy),
                        galley,
                        fg,
                    ));
                } else {
                    out.push(super::ink::shape_from_galley(
                        Pos2::new(r.min.x, cy),
                        galley,
                        fg,
                    ));
                }
            }
        }
        if ink_visible && cd.underline {
            out.push(egui::Shape::line_segment(
                [r.left_bottom(), r.right_bottom()],
                Stroke::new(1.0, fg),
            ));
        }
        if ink_visible && cd.strikethrough {
            out.push(egui::Shape::line_segment(
                [r.left_center(), r.right_center()],
                Stroke::new(1.0, fg),
            ));
        }
        if cd.wide {
            skip_tail = true;
        }
    }
    out
}

/// The per-frame cursor overlay: the block plus the cursor cell's ink in
/// the cursor ink color (the cell's own effective bg at full alpha,
/// else the pane bg color - see [`bg_runs::cursor_ink`]). At most a
/// handful of shapes, rebuilt every paint: cursor moves and blink edges
/// recolor it live without touching any cached row.
pub(crate) fn cursor_shapes(ctx: &egui::Context, rect: Rect, a: &DrawArgs<'_>) -> Vec<egui::Shape> {
    let fr = a.fr;
    let Some((cx, cy)) = cursor_cell(fr) else {
        return Vec::new();
    };
    let Some(row) = fr.cells.get(usize::from(cy)) else {
        return Vec::new();
    };
    // Mirror the row walk: the tail of a wide pair paints nothing (the
    // wide glyph owns the pair), cursor or not.
    if cx > 0 && row.get(usize::from(cx) - 1).is_some_and(|c| c.wide) {
        return Vec::new();
    }
    let Some(cd) = row.get(usize::from(cx)) else {
        return Vec::new();
    };
    // Blink-off (or an unfocused pane's steady-invisible block) still
    // owes the cell's ink in PLAIN color: the row left it holed.
    let show_block = cursor_at(fr, a.cursor_alpha).is_some();
    let cell = a.cell;
    let span: u16 = if cd.wide { 2 } else { 1 };
    let r = cell_rect(rect, cx, cy, cell, span);
    let bg = with_opacity(to_c32(vt_rgb(fr.default_bg)), a.fill_alpha);
    let bg_ink = Color32::from_rgb(bg.r(), bg.g(), bg.b());
    let default_fg = to_c32(vt_rgb(fr.default_fg));
    let sel_opaque = to_c32(a.pal.selection_background);
    // Soft blink: the block fades between the pane bg and the cursor
    // color (alpha 1 = legacy solid block). Peak capped at 0.9 so even
    // the fully-on block keeps a hint of the background under it.
    let cursor_col = fr
        .cursor_color
        .map(vt_rgb)
        .map_or(to_c32(a.pal.cursor), to_c32);
    let cursor_col = crate::render::tokens::lerp_color(bg, cursor_col, a.cursor_alpha.min(0.9));
    let mut out: Vec<egui::Shape> = Vec::with_capacity(5);
    if show_block {
        out.push(egui::Shape::rect_filled(r, 2.0, cursor_col));
    }
    let (base_fg, explicit_bg) = cell_colors(cd, default_fg, bg_ink);
    let ink_bg = if cd.selected {
        sel_opaque
    } else {
        explicit_bg.unwrap_or(bg_ink)
    };
    let fg = if cd.faint {
        crate::render::tokens::lerp_color(base_fg, ink_bg, 0.5)
    } else {
        base_fg
    };
    let ink_visible = !cd.invisible && (!cd.blink || a.blink_on);
    if ink_visible && !cd.text.is_empty() && cd.text != " " {
        // Cursor-block glyph ink: the cell's own effective bg at full
        // alpha (contrast on colored cells), else the pane bg color - a
        // semi-transparent fill would hide it on glass. With the block
        // off the ink is the cell's own plain color, exactly what the
        // row would have painted into the hole.
        let glyph = if show_block {
            bg_runs::cursor_ink(cd, default_fg, sel_opaque, bg_ink)
        } else {
            fg
        };
        let cell_size = if cd.wide { cell.wide_size } else { a.font_size };
        let ink_epoch = super::ink::epoch(ctx);
        if let Some(galley) =
            super::ink::galley(ctx, ink_epoch, cd.text.as_str(), cell_size, cd.italic)
        {
            let cy = r.center().y;
            if cd.bold {
                out.push(super::ink::shape_from_galley(
                    Pos2::new(r.min.x, cy),
                    galley.clone(),
                    glyph,
                ));
                out.push(super::ink::shape_from_galley(
                    Pos2::new(r.min.x + 0.5, cy),
                    galley,
                    glyph,
                ));
            } else {
                out.push(super::ink::shape_from_galley(
                    Pos2::new(r.min.x, cy),
                    galley,
                    glyph,
                ));
            }
        }
    }
    if ink_visible && cd.underline {
        out.push(egui::Shape::line_segment(
            [r.left_bottom(), r.right_bottom()],
            Stroke::new(1.0, fg),
        ));
    }
    if ink_visible && cd.strikethrough {
        out.push(egui::Shape::line_segment(
            [r.left_center(), r.right_center()],
            Stroke::new(1.0, fg),
        ));
    }
    out
}

/// Build one terminal snapshot's egui shapes for `rect` as the layered
/// composition [`bg_shapes`] + every [`row_shapes`] (the cursor cell's
/// ink hoisted out of its row) + [`cursor_shapes`]. The uncached paint
/// path (preedit composition) and tests use this; the row cache paints
/// the layers separately so unchanged rows replay instead of rebuilding.
pub fn frame_shapes(ctx: &egui::Context, rect: Rect, a: &DrawArgs<'_>) -> Vec<egui::Shape> {
    let fr = a.fr;
    let at = cursor_cell(fr);
    let mut out = bg_shapes(rect, a);
    for y in 0..usize::from(fr.rows) {
        let hole = match at {
            Some((cx, cy)) if cy as usize == y => Some(cx),
            _ => None,
        };
        out.extend(row_shapes(ctx, rect, y, hole, a));
    }
    out.extend(cursor_shapes(ctx, rect, a));
    out
}

/// Dimmed placeholder for panes without a live session.
pub fn draw_dead(painter: &Painter, rect: Rect, bg: Color32, fg: Color32, msg: &str, font: f32) {
    painter.rect_filled(rect, 0.0, bg);
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        msg,
        FontId::monospace(font),
        fg,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_conversions_roundtrip() {
        let lt = layout_tree::Rect {
            x: 1.0,
            y: 2.0,
            w: 30.0,
            h: 40.0,
        };
        assert_eq!(lt_rect(egui_rect(lt)), lt);
        let e = Rect::from_min_size(Pos2::new(5.0, 6.0), Vec2::new(7.0, 8.0));
        assert_eq!(egui_rect(lt_rect(e)), e);
    }

    #[test]
    fn merged_bg_paints_one_full_width_rect() {
        // Headless paint (same pattern as the preedit tests): a 5x3
        // frame of uniform red-bg cells must produce EXACTLY ONE red
        // rect shape - not 15 - and its right/bottom sides must bleed
        // to the pane edge (the grid covers only 5*9=45pt of the 49pt
        // pane and 3*18=54pt of the 60pt pane).
        let ctx = egui::Context::default();
        crate::ui::fonts::install(&ctx);
        ctx.begin_pass(egui::RawInput::default());
        let ui = egui::Ui::new(
            ctx.clone(),
            egui::Id::new("grid-bg-test"),
            egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 480.0),
            )),
        );
        let row = || {
            (0..5)
                .map(|_| vt_pane::CellData {
                    text: " ".into(),
                    bg: Some(vt_pane::term::Color {
                        r: 200,
                        g: 20,
                        b: 20,
                    }),
                    ..vt_pane::CellData::default()
                })
                .collect::<Vec<_>>()
        };
        let fr = VtFrame {
            cols: 5,
            rows: 3,
            default_bg: vt_pane::term::Color {
                r: 40,
                g: 42,
                b: 54,
            },
            cells: vec![row(), row(), row()],
            ..Default::default()
        };
        let pane = Rect::from_min_size(Pos2::new(3.0, 5.0), Vec2::new(49.0, 60.0));
        draw_frame(
            ui.painter(),
            pane,
            &DrawArgs {
                fr: &fr,
                pal: &theme::builtin::dracula(),
                cell: CellSize {
                    w: 9.0,
                    h: 18.0,
                    wide_size: 15.0,
                    w_px: 9,
                    h_px: 18,
                },
                font_size: 15.0,
                cursor_alpha: 0.0,
                blink_on: true,
                fill_alpha: 0.5,
            },
        );
        let mut out = ctx.end_pass();
        let red = with_opacity(Color32::from_rgb(200, 20, 20), 0.5);
        let reds: Vec<&egui::Shape> = out
            .shapes
            .iter()
            .filter(|cs| matches!(&cs.shape, egui::Shape::Rect(r) if r.fill == red))
            .map(|cs| &cs.shape)
            .collect();
        assert_eq!(reds.len(), 1, "one merged run, not one rect per cell");
        let egui::Shape::Rect(r) = reds[0] else {
            unreachable!("filtered to rects above");
        };
        assert_eq!(r.rect.left(), pane.left());
        assert_eq!(
            r.rect.right(),
            pane.right(),
            "full-width runs bleed into the pane remainder"
        );
        assert_ne!(r.rect.width(), 5.0 * 9.0, "must not stop at the grid edge");
        assert_eq!(
            r.rect.bottom(),
            pane.bottom(),
            "full-height runs bleed into the pane bottom remainder"
        );
        assert_ne!(
            r.rect.height(),
            3.0 * 18.0,
            "must not stop at the grid bottom"
        );
        // Only the pane bg fill remains as the other solid rect.
        let pane_bg = with_opacity(Color32::from_rgb(40, 42, 54), 0.5);
        let bg_rects = out
            .shapes
            .iter()
            .filter(|cs| matches!(&cs.shape, egui::Shape::Rect(r) if r.fill == pane_bg))
            .count();
        assert_eq!(bg_rects, 1);
        out.textures_delta.clear();
    }

    #[test]
    fn wide_glyph_at_wide_size_spans_two_cells() {
        // Headless context: one begin/end pass initializes the font
        // atlas (fonts_mut panics before the first pass).
        let ctx = egui::Context::default();
        crate::ui::fonts::install(&ctx);
        ctx.begin_pass(egui::RawInput::default());
        ctx.end_pass().textures_delta.clear();
        let ppp = ctx.pixels_per_point();

        // The invariant that matters (any size): a wide glyph painted at
        // wide_size fills exactly two narrow cells. With the Maple
        // primary font (adv(汉) == 2*adv(M)) the scale converges to ~1.0,
        // so wide_size lands on font_size within quantization noise.
        let probe = |size: f32| {
            let cell = measure_cells(&ctx, size);
            let advance = ctx.fonts_mut(|f| {
                f.layout_no_wrap(
                    "\u{6C49}".to_owned(),
                    FontId::monospace(cell.wide_size),
                    Color32::WHITE,
                )
                .rect
                .width()
            });
            (cell, advance)
        };

        // Default size: the Maple advance (0.6em) * 15 is exactly 9.0
        // device pixels, so the snapped pitch is integral with no
        // rounding loss (ppp == 1.0 in this headless context).
        let (cell, advance) = probe(crate::state::DEFAULT_FONT_SIZE);
        assert!(
            (cell.w * ppp).fract() < 1e-4 && (cell.h * ppp).fract() < 1e-4,
            "snapped pitch must be whole device pixels (w {}, h {})",
            cell.w * ppp,
            cell.h * ppp
        );
        assert!(
            (cell.w * ppp - 9.0).abs() < 1e-4,
            "Maple 15pt pitch should be exactly 9px, got {}",
            cell.w * ppp
        );
        assert!(
            (advance - 2.0 * cell.w).abs() < 0.05,
            "wide advance {advance} should fill two cells ({}pts)",
            2.0 * cell.w
        );
        assert!(
            (cell.wide_size - crate::state::DEFAULT_FONT_SIZE).abs() < 0.2,
            "wide scale should converge to ~1.0 (got {}; ~1.2 means the Noto fallback won the probe)",
            cell.wide_size
        );

        // 14pt is the snapping case: raw Maple advance 8.4pt quantizes
        // down to a whole 8px pitch, wide cells to 16px, and the scaled
        // wide font still fills the two-cell span exactly.
        let (cell, advance) = probe(14.0);
        assert_eq!(cell.w * ppp, 8.0);
        assert_eq!(cell.w_px, 8);
        assert!(
            (advance - 2.0 * cell.w).abs() < 0.05,
            "wide advance {advance} should fill two snapped cells ({}pts)",
            2.0 * cell.w
        );
    }

    #[test]
    fn terminal_ink_styles_affect_painted_shapes() {
        let ctx = egui::Context::default();
        crate::ui::fonts::install(&ctx);
        ctx.begin_pass(egui::RawInput::default());
        let ui = egui::Ui::new(
            ctx.clone(),
            egui::Id::new("ink-style-test"),
            egui::UiBuilder::new()
                .max_rect(Rect::from_min_size(Pos2::ZERO, Vec2::new(200.0, 80.0))),
        );
        let cell = |text: &str| vt_pane::CellData {
            text: text.into(),
            fg: Some(vt_pane::term::Color {
                r: 200,
                g: 100,
                b: 50,
            }),
            ..Default::default()
        };
        let fr = VtFrame {
            cols: 4,
            rows: 1,
            default_bg: vt_pane::term::Color {
                r: 40,
                g: 42,
                b: 54,
            },
            cells: vec![vec![
                vt_pane::CellData {
                    bold: true,
                    ..cell("A")
                },
                vt_pane::CellData {
                    faint: true,
                    italic: true,
                    ..cell("B")
                },
                vt_pane::CellData {
                    invisible: true,
                    ..cell("C")
                },
                vt_pane::CellData {
                    blink: true,
                    ..cell("D")
                },
            ]],
            ..Default::default()
        };
        let bg = Color32::from_rgb(40, 42, 54);
        draw_frame(
            ui.painter(),
            Rect::from_min_size(Pos2::ZERO, Vec2::new(36.0, 18.0)),
            &DrawArgs {
                fr: &fr,
                pal: &theme::builtin::dracula(),
                cell: CellSize {
                    w: 9.0,
                    h: 18.0,
                    wide_size: 15.0,
                    w_px: 9,
                    h_px: 18,
                },
                font_size: 15.0,
                cursor_alpha: 0.0,
                blink_on: false,
                fill_alpha: 1.0,
            },
        );
        let mut out = ctx.end_pass();
        let ink: Vec<&egui::epaint::TextShape> = out
            .shapes
            .iter()
            .filter_map(|s| {
                if let egui::Shape::Text(t) = &s.shape {
                    Some(t)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            ink.len(),
            3,
            "bold doubles A; faint B remains; hidden C/D paint nothing"
        );
        assert_eq!(
            ink[2].fallback_color,
            crate::render::tokens::lerp_color(Color32::from_rgb(200, 100, 50), bg, 0.5)
        );
        assert!(ink[2].galley.job.sections[0].format.italics);
        let row = &ink[2].galley.rows[0];
        let vertices = &row.visuals.mesh.vertices;
        let glyph = row.visuals.glyph_vertex_range.start;
        assert!(
            vertices[glyph].pos.x > vertices[glyph + 2].pos.x,
            "epaint must slant italic glyphs at tessellation"
        );
        out.textures_delta.clear();
    }

    #[test]
    fn frame_default_colors_drive_background_and_plain_ink() {
        let ctx = egui::Context::default();
        crate::ui::fonts::install(&ctx);
        ctx.begin_pass(egui::RawInput::default());
        let ui = egui::Ui::new(
            ctx.clone(),
            egui::Id::new("frame-default-colors"),
            egui::UiBuilder::new().max_rect(Rect::from_min_size(Pos2::ZERO, Vec2::new(40.0, 30.0))),
        );
        let fr = VtFrame {
            cols: 1,
            rows: 1,
            default_fg: vt_pane::term::Color {
                r: 18,
                g: 52,
                b: 86,
            },
            default_bg: vt_pane::term::Color {
                r: 171,
                g: 205,
                b: 239,
            },
            cells: vec![vec![vt_pane::CellData {
                text: "A".into(),
                ..Default::default()
            }]],
            ..Default::default()
        };
        draw_frame(
            ui.painter(),
            Rect::from_min_size(Pos2::ZERO, Vec2::new(9.0, 18.0)),
            &DrawArgs {
                fr: &fr,
                pal: &theme::builtin::dracula(),
                cell: CellSize {
                    w: 9.0,
                    h: 18.0,
                    wide_size: 15.0,
                    w_px: 9,
                    h_px: 18,
                },
                font_size: 15.0,
                cursor_alpha: 0.0,
                blink_on: true,
                fill_alpha: 1.0,
            },
        );
        let mut out = ctx.end_pass();
        assert!(out.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Rect(r) if r.fill == Color32::from_rgb(171, 205, 239))
        }));
        assert!(out.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Text(t) if t.fallback_color == Color32::from_rgb(18, 52, 86))
        }));
        out.textures_delta.clear();
    }
}
