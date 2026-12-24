use super::*;

fn test_ctx() -> Context {
    let ctx = Context::default();
    crate::ui::fonts::install(&ctx);
    ctx.begin_pass(egui::RawInput::default());
    ctx
}

#[test]
fn reuses_cached_arc_and_invalidates_on_epoch_change() {
    let ctx = test_ctx();
    let ep = epoch(&ctx);
    let font = FontId::proportional(13.0);
    let g1 = layout_no_wrap_with_epoch(&ctx, ep, "tab-alpha", font.clone());
    let g2 = layout_no_wrap_with_epoch(&ctx, ep, "tab-alpha", font.clone());
    assert!(Arc::ptr_eq(&g1, &g2), "identical label must reuse Arc");

    let g_mono = layout_no_wrap_with_epoch(&ctx, ep, "tab-alpha", FontId::monospace(13.0));
    assert!(
        !Arc::ptr_eq(&g1, &g_mono),
        "different family uses distinct bucket"
    );

    let batch1 = layout_batch_arc_with_epoch(&ctx, ep, font.clone(), &["tab-alpha", "tab-new"]);
    let batch2 = layout_batch_arc_with_epoch(&ctx, ep, font.clone(), &["tab-alpha", "tab-new"]);
    assert!(
        Arc::ptr_eq(&batch1, &batch2),
        "unchanged batch must reuse the exact Arc<[Arc<Galley>]>"
    );
    assert!(
        Arc::ptr_eq(&batch1[0], &g1),
        "partial miss keeps prior hits"
    );

    let next_ep = ChromeEpoch {
        ppp_bits: 2.0_f32.to_bits(),
        ..ep
    };
    let _g3 = layout_no_wrap_with_epoch(&ctx, next_ep, "tab-beta", font.clone());
    CACHE.with(|c| {
        let guard = c.borrow();
        assert_eq!(guard.epoch, Some(next_ep), "epoch must advance");
        assert_eq!(guard.len, 1, "previous epoch entries must be cleared");
        assert!(guard.last_batch.is_none());
    });
    ctx.end_pass().textures_delta.clear();

    let ctx2 = test_ctx();
    let ep2 = epoch(&ctx2);
    let g_other = layout_no_wrap_with_epoch(&ctx2, ep2, "tab-alpha", font);
    assert!(
        !Arc::ptr_eq(&g1, &g_other),
        "distinct contexts must not share galleys"
    );
    ctx2.end_pass().textures_delta.clear();
}

#[test]
fn cache_evicts_cleanly_at_capacity() {
    let ctx = test_ctx();
    let ep = epoch(&ctx);
    let font = FontId::proportional(13.0);
    for i in 0..(MAX_ENTRIES + 20) {
        let s = format!("label-{i}");
        let _ = layout_no_wrap_with_epoch(&ctx, ep, &s, font.clone());
    }
    CACHE.with(|c| {
        let guard = c.borrow();
        assert!(guard.len <= MAX_ENTRIES, "len={} exceeded cap", guard.len);
    });
    ctx.end_pass().textures_delta.clear();
}
