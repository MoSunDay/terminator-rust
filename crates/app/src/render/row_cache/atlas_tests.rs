use super::*;

/// P0/P1 regression: a row mixing cached ASCII + atlas-growing CJK renders ALL
/// glyphs, and earlier rows (`y=0`) re-bake against the final atlas size.
#[test]
fn mixed_cached_ascii_and_atlas_growing_cjk_row_renders_all_glyphs() {
    let (ctx, ui) = test_ui("row-cache-mixed-ascii-cjk-growth");
    let mut cache = Cache::default();
    let cell = CellSize {
        w: 64.0,
        h: 72.0,
        wide_size: 64.0,
        w_px: 64,
        h_px: 72,
    };
    let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(768.0, 144.0));
    let mut st = style(&ctx);
    st.rect = rect;
    st.cell = cell;
    st.font_size = 60.0;

    let mut fr1 = frame(2, vec![1, 1]);
    fr1.cols = 42;
    fr1.cells = vec![vec![CellData::default(); 42]; 2].into();
    fr1.cursor.visible = false;
    fr1.cells[0][0].text = "A".into();
    fr1.cells[0][1].text = "B".into();
    vt_pane::term::refresh_hashes(&mut fr1);
    let pal = dracula();
    let mk_args = |fr| DrawArgs {
        fr,
        pal: &pal,
        cell,
        font_size: 60.0,
        cursor_alpha: 0.0,
        blink_on: true,
        fill_alpha: 1.0,
    };
    cache.paint(&ctx, ui.painter(), 9, st, 1, &mk_args(&fr1));
    drain(&ctx);

    let ui2 = egui::Ui::new(
        ctx.clone(),
        egui::Id::new("row-cache-mixed-2"),
        egui::UiBuilder::new().max_rect(rect),
    );
    let mut fr2 = fr1.clone();
    fr2.row_gens = vec![1, 2];
    fr2.cells[1][0].text = "A".into();
    for (i, ch) in
        "一二三四五六七八九十甲乙丙丁戊己庚辛壬癸子丑寅卯辰巳午未申酉戌亥天地玄黄宇宙洪荒"
            .chars()
            .enumerate()
    {
        fr2.cells[1][1 + i].text = ch.into();
    }
    vt_pane::term::refresh_hashes(&mut fr2);
    let before = ctx.fonts(|f| f.font_image_size());
    st.bake = super::super::BakeKey::for_context(&ctx);
    let a2 = mk_args(&fr2);
    cache.paint(&ctx, ui2.painter(), 9, st, 2, &a2);
    assert_ne!(
        before,
        ctx.fonts(|f| f.font_image_size()),
        "CJK row must grow atlas"
    );

    let mut out = ctx.end_pass();
    out.textures_delta.clear();
    let got: Vec<_> = out
        .shapes
        .iter()
        .flat_map(|c| match &c.shape {
            egui::Shape::Mesh(m) => m.vertices.clone(),
            _ => Vec::new(),
        })
        .collect();
    ctx.begin_pass(egui::RawInput::default());
    let final_key = super::super::BakeKey::for_context(&ctx);
    let mut want = Vec::new();
    for m in super::super::mesh::bake(1.0, final_key, grid::bg_shapes(rect, &a2)) {
        want.extend(m.vertices.iter().copied());
    }
    for y in 0..2 {
        for m in
            super::super::mesh::bake(1.0, final_key, grid::row_shapes(&ctx, rect, y, None, &a2))
        {
            want.extend(m.vertices.iter().copied());
        }
    }
    assert_eq!(
        got.len(),
        want.len(),
        "row 0 and mixed row 1 must emit every glyph"
    );
    for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
        assert!(
            (g.pos - w.pos).length() < 1e-4 && (g.uv - w.uv).length() < 1e-5 && g.color == w.color,
            "vertex {i} diverged: got {g:?} vs want {w:?}"
        );
    }
    drain(&ctx);
}
