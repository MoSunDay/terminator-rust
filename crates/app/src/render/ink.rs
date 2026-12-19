//! Paint styled terminal text without changing its fixed cell advance.
//!
//! Single-cell terminal glyphs are cached as color-independent `Arc<Galley>`
//! instances (laid out with [`Color32::PLACEHOLDER`], which epaint's
//! tessellator substitutes with each [`egui::Shape::galley`]'s `fallback_color`
//! at bake time). Caching eliminates per-cell `String`/`LayoutJob` allocations,
//! `Context::fonts_mut` write locks, and repeated HarfBuzz shaping on dense TUI
//! redraws while preserving bit-for-bit identical vertices.
//!
//! Plain data + free functions (no OOP methods).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use egui::{Color32, Context, FontId, Galley, Id, Pos2};

const ASCII_START: u8 = b'!';
const ASCII_END: u8 = b'~';
const ASCII_LEN: usize = (ASCII_END - ASCII_START + 1) as usize;
const MAX_OTHER_ENTRIES: usize = 4096;

static NEXT_CTX_ID: AtomicU64 = AtomicU64::new(1);

/// Invalidation identity for the thread-local glyph galley cache.
///
/// Keyed by a monotonic per-`Context` id (so independent test/app contexts
/// never share atlas UVs), `pixels_per_point` (layout rounds to physical
/// pixels), and the current font atlas dimensions (catches atlas rebuilds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheEpoch {
    ctx_id: u64,
    ppp_bits: u32,
    atlas_size: [usize; 2],
}

type AsciiTable = [Option<Option<Arc<Galley>>>; ASCII_LEN];

struct GlyphCache {
    epoch: Option<CacheEpoch>,
    ascii: Vec<(u64, Box<AsciiTable>)>,
    other: HashMap<u64, HashMap<String, Option<Arc<Galley>>>>,
    other_len: usize,
}

thread_local! {
    static GLYPH_CACHE: RefCell<GlyphCache> = RefCell::new(GlyphCache {
        epoch: None,
        ascii: Vec::new(),
        other: HashMap::new(),
        other_len: 0,
    });
}

fn style_key(font_size: f32, italic: bool) -> u64 {
    ((font_size.to_bits() as u64) << 1) | u64::from(italic)
}

fn ascii_index(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.len() == 1 && (ASCII_START..=ASCII_END).contains(&bytes[0]) {
        Some((bytes[0] - ASCII_START) as usize)
    } else {
        None
    }
}

fn ensure_epoch(cache: &mut GlyphCache, epoch: CacheEpoch) {
    if cache.epoch != Some(epoch) {
        cache.epoch = Some(epoch);
        cache.ascii.clear();
        cache.other.clear();
        cache.other_len = 0;
    }
}

fn lookup_cached(
    cache: &mut GlyphCache,
    epoch: CacheEpoch,
    key: u64,
    text: &str,
) -> Option<Option<Arc<Galley>>> {
    ensure_epoch(cache, epoch);
    if let Some(idx) = ascii_index(text) {
        return cache
            .ascii
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, table)| table[idx].clone());
    }
    cache
        .other
        .get(&key)
        .and_then(|bucket| bucket.get(text))
        .cloned()
}

fn store_cached(
    cache: &mut GlyphCache,
    epoch: CacheEpoch,
    key: u64,
    text: &str,
    val: Option<Arc<Galley>>,
) {
    ensure_epoch(cache, epoch);
    if let Some(idx) = ascii_index(text) {
        if let Some((_, table)) = cache.ascii.iter_mut().find(|(k, _)| *k == key) {
            table[idx] = Some(val);
            return;
        }
        let mut table: Box<AsciiTable> = Box::new(std::array::from_fn(|_| None));
        table[idx] = Some(val);
        cache.ascii.push((key, table));
        return;
    }
    if cache.other_len >= MAX_OTHER_ENTRIES {
        cache.other.clear();
        cache.other_len = 0;
    }
    let bucket = cache.other.entry(key).or_default();
    if bucket.insert(text.to_owned(), val).is_none() {
        cache.other_len += 1;
    }
}

fn layout_placeholder(
    ctx: &Context,
    text: &str,
    font_size: f32,
    italic: bool,
) -> Option<Arc<Galley>> {
    let mut job = egui::text::LayoutJob::simple_singleline(
        text.to_owned(),
        FontId::monospace(font_size),
        Color32::PLACEHOLDER,
    );
    for section in &mut job.sections {
        section.format.italics = italic;
    }
    let galley = ctx.fonts_mut(|f| f.layout_job(job));
    if galley.is_empty() || galley.rows.iter().all(|r| r.visuals.mesh.is_empty()) {
        None
    } else {
        Some(galley)
    }
}

/// Snapshot the cache invalidation epoch once per row/paint pass.
pub fn epoch(ctx: &Context) -> CacheEpoch {
    let id = Id::new("ink_glyph_cache_ctx_id");
    let ctx_id = ctx.data(|d| d.get_temp::<u64>(id)).unwrap_or_else(|| {
        let fresh = NEXT_CTX_ID.fetch_add(1, Ordering::Relaxed);
        ctx.data_mut(|d| d.insert_temp(id, fresh));
        fresh
    });
    CacheEpoch {
        ctx_id,
        ppp_bits: ctx.pixels_per_point().to_bits(),
        atlas_size: ctx.fonts(|f| f.font_image_size()),
    }
}

/// Look up or lay out one cell's color-independent glyph galley.
///
/// Empty cells and plain ASCII spaces (`" "`) produce no glyph vertices and
/// return `None` immediately without touching the font lock or cache.
pub fn galley(
    ctx: &Context,
    epoch: CacheEpoch,
    text: &str,
    font_size: f32,
    italic: bool,
) -> Option<Arc<Galley>> {
    if text.is_empty() || text == " " {
        return None;
    }
    let key = style_key(font_size, italic);
    if let Some(hit) = GLYPH_CACHE.with(|c| lookup_cached(&mut c.borrow_mut(), epoch, key, text)) {
        return hit;
    }
    let built = layout_placeholder(ctx, text, font_size, italic);
    GLYPH_CACHE.with(|c| store_cached(&mut c.borrow_mut(), epoch, key, text, built.clone()));
    built
}

/// Turn a cached color-independent galley into a positioned [`egui::Shape`],
/// vertically centered on `center_left` and colored with `color`.
pub fn shape_from_galley(center_left: Pos2, galley: Arc<Galley>, color: Color32) -> egui::Shape {
    let pos = Pos2::new(center_left.x, center_left.y - galley.size().y / 2.0);
    egui::Shape::galley(pos, galley, color)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::{ClippedShape, Tessellator};
    use egui::Rect;

    fn test_ctx() -> Context {
        let ctx = Context::default();
        crate::ui::fonts::install(&ctx);
        ctx.begin_pass(egui::RawInput::default());
        ctx
    }

    #[test]
    fn space_and_empty_short_circuit_to_none() {
        let ctx = test_ctx();
        let ep = epoch(&ctx);
        assert!(galley(&ctx, ep, "", 15.0, false).is_none());
        assert!(galley(&ctx, ep, " ", 15.0, false).is_none());
        assert!(galley(&ctx, ep, " ", 15.0, true).is_none());
        ctx.end_pass().textures_delta.clear();
    }

    #[test]
    fn cached_galley_reuses_arc_across_calls_and_colors() {
        let ctx = test_ctx();
        let ep = epoch(&ctx);
        let a1 = galley(&ctx, ep, "A", 15.0, false).expect("A");
        let a2 = galley(&ctx, ep, "A", 15.0, false).expect("A cached");
        assert!(Arc::ptr_eq(&a1, &a2), "ASCII cache hit must reuse Arc");
        let ai = galley(&ctx, ep, "A", 15.0, true).expect("A italic");
        assert!(!Arc::ptr_eq(&a1, &ai), "italic uses a distinct entry");
        let han1 = galley(&ctx, ep, "\u{6C49}", 15.0, false).expect("Han");
        let han2 = galley(&ctx, ep, "\u{6C49}", 15.0, false).expect("Han cached");
        assert!(
            Arc::ptr_eq(&han1, &han2),
            "non-ASCII cache hit must reuse Arc"
        );
        ctx.end_pass().textures_delta.clear();
    }

    #[test]
    fn placeholder_galley_tessellates_identically_to_direct_color_layout() {
        let ctx = test_ctx();
        let ep = epoch(&ctx);
        let pos = Pos2::new(12.0, 24.0);
        let red = Color32::from_rgb(220, 60, 80);
        let blue = Color32::from_rgb(40, 140, 240);
        for (text, italic, color) in [
            ("G", false, red),
            ("G", true, blue),
            ("\u{6C49}", false, blue),
        ] {
            let cached = shape_from_galley(
                pos,
                galley(&ctx, ep, text, 15.0, italic).expect("cached"),
                color,
            );
            let mut job = egui::text::LayoutJob::simple_singleline(
                text.to_owned(),
                FontId::monospace(15.0),
                color,
            );
            for s in &mut job.sections {
                s.format.italics = italic;
            }
            let direct_galley = ctx.fonts_mut(|f| f.layout_job(job));
            let direct = shape_from_galley(pos, direct_galley, color);

            let atlas = ctx.fonts(|f| f.font_image_size());
            let opts = ctx.tessellation_options(|o| *o);
            let tess = |shape| {
                Tessellator::new(1.0, opts, atlas, Vec::new())
                    .tessellate_shapes(vec![ClippedShape {
                        clip_rect: Rect::EVERYTHING,
                        shape,
                    }])
                    .into_iter()
                    .flat_map(|p| match p.primitive {
                        egui::epaint::Primitive::Mesh(m) => m.vertices,
                        _ => Vec::new(),
                    })
                    .collect::<Vec<_>>()
            };
            let got = tess(cached);
            let want = tess(direct);
            assert_eq!(got.len(), want.len(), "vertex count for {text:?}");
            for (g, w) in got.iter().zip(want.iter()) {
                assert_eq!(g.pos, w.pos);
                assert_eq!(g.uv, w.uv);
                assert_eq!(g.color, w.color);
            }
        }
        ctx.end_pass().textures_delta.clear();
    }

    #[test]
    fn distinct_contexts_never_share_cached_galleys() {
        let ctx1 = test_ctx();
        let ep1 = epoch(&ctx1);
        let g1 = galley(&ctx1, ep1, "Z", 15.0, false).expect("Z in ctx1");
        ctx1.end_pass().textures_delta.clear();

        let ctx2 = test_ctx();
        let ep2 = epoch(&ctx2);
        assert_ne!(ep1.ctx_id, ep2.ctx_id);
        let g2 = galley(&ctx2, ep2, "Z", 15.0, false).expect("Z in ctx2");
        assert!(!Arc::ptr_eq(&g1, &g2));
        ctx2.end_pass().textures_delta.clear();
    }
}
