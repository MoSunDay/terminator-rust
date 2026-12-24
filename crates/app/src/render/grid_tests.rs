use super::*;

fn test_cell() -> CellSize {
    CellSize {
        w: 9.0,
        h: 18.0,
        wide_size: 15.0,
        w_px: 9,
        h_px: 18,
    }
}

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
        cells: vec![row(), row(), row()].into(),
        ..Default::default()
    };
    let pane = Rect::from_min_size(Pos2::new(3.0, 5.0), Vec2::new(49.0, 60.0));
    draw_frame(
        ui.painter(),
        pane,
        &DrawArgs {
            fr: &fr,
            pal: &theme::builtin::dracula(),
            cell: test_cell(),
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
        egui::UiBuilder::new().max_rect(Rect::from_min_size(Pos2::ZERO, Vec2::new(200.0, 80.0))),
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
        ]]
        .into(),
        ..Default::default()
    };
    let bg = Color32::from_rgb(40, 42, 54);
    draw_frame(
        ui.painter(),
        Rect::from_min_size(Pos2::ZERO, Vec2::new(36.0, 18.0)),
        &DrawArgs {
            fr: &fr,
            pal: &theme::builtin::dracula(),
            cell: test_cell(),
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
        }]]
        .into(),
        ..Default::default()
    };
    let cell = test_cell();
    draw_frame(
        ui.painter(),
        Rect::from_min_size(Pos2::ZERO, Vec2::new(9.0, 18.0)),
        &DrawArgs {
            fr: &fr,
            pal: &theme::builtin::dracula(),
            cell,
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

#[test]
fn glass_bg_ink_preserves_unpremultiplied_light_bg() {
    let ctx = egui::Context::default();
    crate::ui::fonts::install(&ctx);
    ctx.begin_pass(egui::RawInput::default());
    let fr = VtFrame {
        cols: 2,
        rows: 1,
        default_fg: vt_pane::term::Color {
            r: 20,
            g: 20,
            b: 20,
        },
        default_bg: vt_pane::term::Color {
            r: 240,
            g: 235,
            b: 220,
        },
        cursor: vt_pane::FrameCursor {
            x: 0,
            y: 0,
            visible: true,
            ..Default::default()
        },
        cells: vec![vec![
            vt_pane::CellData {
                text: "C".into(),
                ..Default::default()
            },
            vt_pane::CellData {
                text: "I".into(),
                inverse: true,
                ..Default::default()
            },
        ]]
        .into(),
        ..Default::default()
    };
    let a = DrawArgs {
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
        cursor_alpha: 1.0,
        blink_on: true,
        fill_alpha: 0.0,
    };
    let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(18.0, 18.0));
    let want = Color32::from_rgb(240, 235, 220);
    assert!(row_shapes(&ctx, rect, 0, Some(0), &a)
        .iter()
        .any(|s| matches!(s, egui::Shape::Text(t) if t.fallback_color == want)));
    assert!(cursor_shapes(&ctx, rect, &a)
        .iter()
        .any(|s| matches!(s, egui::Shape::Text(t) if t.fallback_color == want)));
    ctx.end_pass().textures_delta.clear();
}
