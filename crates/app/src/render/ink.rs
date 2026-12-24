//! Paint styled terminal text without changing its fixed cell advance.
//!
//! Single-cell terminal glyphs are cached both as color-independent
//! `Arc<Galley>` (for uncached/reference `Shape` paths) and as pre-tessellated
//! local [`BakedGlyph`] vertex/index templates (for the direct mesh emitter in
//! `row_cache::direct`, bypassing per-cell `Shape::Text` + `Tessellator::new`).
//!
//! Plain data + free functions (no OOP methods).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use egui::epaint::Vertex;
use egui::{Color32, Context, FontId, Galley, Id, Pos2, TextureId};

const ASCII_START: u8 = b'!';
const ASCII_END: u8 = b'~';
const ASCII_LEN: usize = (ASCII_END - ASCII_START + 1) as usize;
const MAX_OTHER_ENTRIES: usize = 4096;

static NEXT_CTX_ID: AtomicU64 = AtomicU64::new(1);

/// Unique non-placeholder sentinel passed as `fallback_color` when pre-baking
/// template glyphs so monochrome vertices are unambiguously recolored at emit
/// time while preserving any multi-color glyph vertices.
pub(crate) const TEMPLATE_COLOR: Color32 = Color32::from_rgba_premultiplied(1, 254, 3, 254);

/// Invalidation identity for the thread-local glyph & baked-quad cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheEpoch {
    ctx_id: u64,
    ppp_bits: u32,
    atlas_size: [usize; 2],
    round_text: bool,
}

/// Pre-tessellated glyph geometry: inline 4-vertex quad for 99.99% of terminal
/// cells (zero heap allocations), spilling to `Arc` slices only for rare
/// multi-quad grapheme clusters.
#[derive(Clone)]
pub enum BakedGeom {
    Quad {
        verts: [Vertex; 4],
        indices: [u8; 6],
    },
    Multi {
        vertices: Arc<[Vertex]>,
        indices: Arc<[u32]>,
    },
}

/// Pre-tessellated local glyph template (baked at `Pos2::ZERO` with
/// `TEMPLATE_COLOR`, ready to stamp directly into a row `Mesh` by adding
/// `(ox, oy)` and substituting `TEMPLATE_COLOR -> fg`).
#[derive(Clone)]
pub struct BakedGlyph {
    pub size_y: f32,
    pub texture_id: TextureId,
    pub geom: BakedGeom,
}

#[derive(Clone)]
struct CachedEntry {
    galley: Option<Arc<Galley>>,
    baked: Option<BakedGlyph>,
}

type AsciiTable = [Option<CachedEntry>; ASCII_LEN];

struct GlyphCache {
    epoch: Option<CacheEpoch>,
    ascii: Vec<(u64, Box<AsciiTable>)>,
    other: HashMap<u64, HashMap<String, CachedEntry>>,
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

#[inline]
pub(crate) fn style_key(font_size: f32, italic: bool) -> u64 {
    ((font_size.to_bits() as u64) << 1) | u64::from(italic)
}

#[inline]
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

fn lookup_entry<'a>(cache: &'a GlyphCache, key: u64, text: &str) -> Option<&'a CachedEntry> {
    if let Some(idx) = ascii_index(text) {
        return cache
            .ascii
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, table)| table[idx].as_ref());
    }
    cache.other.get(&key).and_then(|bucket| bucket.get(text))
}

fn store_entry(cache: &mut GlyphCache, epoch: CacheEpoch, key: u64, text: &str, val: CachedEntry) {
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

fn layout_job_for(text: &str, font_size: f32, italic: bool) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::simple_singleline(
        text.to_owned(),
        FontId::monospace(font_size),
        Color32::PLACEHOLDER,
    );
    for section in &mut job.sections {
        section.format.italics = italic;
    }
    job
}

fn non_empty_galley(galley: Arc<Galley>) -> Option<Arc<Galley>> {
    if galley.is_empty() || galley.rows.iter().all(|r| r.visuals.mesh.is_empty()) {
        None
    } else {
        Some(galley)
    }
}

/// Extract normalized local glyph vertices directly from `galley.rows` without
/// instantiating `epaint::Tessellator` (matches `epaint::Tessellator::tessellate_text`
/// vertex-for-vertex for unrotated `Pos2::ZERO` galleys with `fallback_color = TEMPLATE_COLOR`).
fn bake_galley_template(galley: &Arc<Galley>, atlas_size: [usize; 2]) -> Option<BakedGlyph> {
    if galley.is_empty() {
        return None;
    }
    let uv_x = 1.0 / atlas_size[0].max(1) as f32;
    let uv_y = 1.0 / atlas_size[1].max(1) as f32;

    // Fast path: single non-empty row containing a single 4-vertex/6-index quad
    // (99.99% of terminal glyphs) — zero heap allocations.
    if galley.rows.len() == 1 {
        let row = &galley.rows[0];
        let src = &row.visuals.mesh;
        if src.is_empty() {
            return None;
        }
        if src.vertices.len() == 4 && src.indices.len() == 6 {
            let row_off = row.pos.to_vec2();
            let mut verts = [Vertex::default(); 4];
            for (dst, v) in verts.iter_mut().zip(src.vertices.iter()) {
                *dst = Vertex {
                    pos: v.pos + row_off,
                    uv: Pos2::new(v.uv.x * uv_x, v.uv.y * uv_y),
                    color: if v.color == Color32::PLACEHOLDER {
                        TEMPLATE_COLOR
                    } else {
                        v.color
                    },
                };
            }
            let mut indices = [0u8; 6];
            for (dst, &idx) in indices.iter_mut().zip(src.indices.iter()) {
                *dst = idx as u8;
            }
            return Some(BakedGlyph {
                size_y: galley.size().y,
                texture_id: src.texture_id,
                geom: BakedGeom::Quad { verts, indices },
            });
        }
    }

    let mut vertices = Vec::with_capacity(galley.num_vertices);
    let mut indices = Vec::with_capacity(galley.num_indices);
    let mut texture_id = TextureId::default();
    for row in &galley.rows {
        let src = &row.visuals.mesh;
        if src.is_empty() {
            continue;
        }
        texture_id = src.texture_id;
        let base = vertices.len() as u32;
        let row_off = row.pos.to_vec2();
        indices.extend(src.indices.iter().map(|&idx| base + idx));
        vertices.extend(src.vertices.iter().map(|v| Vertex {
            pos: v.pos + row_off,
            uv: Pos2::new(v.uv.x * uv_x, v.uv.y * uv_y),
            color: if v.color == Color32::PLACEHOLDER {
                TEMPLATE_COLOR
            } else {
                v.color
            },
        }));
    }
    if vertices.is_empty() {
        return None;
    }
    Some(BakedGlyph {
        size_y: galley.size().y,
        texture_id,
        geom: BakedGeom::Multi {
            vertices: vertices.into_boxed_slice().into(),
            indices: indices.into_boxed_slice().into(),
        },
    })
}

fn build_entry(
    ctx: &Context,
    text: &str,
    font_size: f32,
    italic: bool,
) -> (CachedEntry, [usize; 2]) {
    let (galley, atlas_after) = ctx.fonts_mut(|f| {
        let g = non_empty_galley(f.layout_job(layout_job_for(text, font_size, italic)));
        (g, f.font_image_size())
    });
    let baked = galley
        .as_ref()
        .and_then(|g| bake_galley_template(g, atlas_after));
    (CachedEntry { galley, baked }, atlas_after)
}

/// Snapshot the unique per-Context cache ID once per `row_cache::Cache`.
pub(crate) fn ctx_id(ctx: &Context) -> u64 {
    let id = Id::new("ink_glyph_cache_ctx_id");
    ctx.data(|d| d.get_temp::<u64>(id)).unwrap_or_else(|| {
        let fresh = NEXT_CTX_ID.fetch_add(1, Ordering::Relaxed);
        ctx.data_mut(|d| d.insert_temp(id, fresh));
        fresh
    })
}

/// Build a [`CacheEpoch`] from pre-fetched paint parameters without locking `ctx`.
#[inline]
pub(crate) fn epoch_from_parts(
    ctx_id: u64,
    ppp: f32,
    atlas_size: [usize; 2],
    round_text: bool,
) -> CacheEpoch {
    CacheEpoch {
        ctx_id,
        ppp_bits: ppp.to_bits(),
        atlas_size,
        round_text,
    }
}

/// Snapshot the cache invalidation epoch once per row/paint pass.
pub fn epoch(ctx: &Context) -> CacheEpoch {
    epoch_from_parts(
        ctx_id(ctx),
        ctx.pixels_per_point(),
        ctx.fonts(|f| f.font_image_size()),
        ctx.tessellation_options(|o| o.round_text_to_pixels),
    )
}

/// Update `epoch.atlas_size` without re-locking `ctx.data` or `tessellation_options`.
#[inline]
pub(crate) fn with_atlas(mut ep: CacheEpoch, atlas_size: [usize; 2]) -> CacheEpoch {
    ep.atlas_size = atlas_size;
    ep
}

/// Look up or lay out one cell's color-independent glyph galley.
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
    let hit = GLYPH_CACHE.with(|c| {
        let mut guard = c.borrow_mut();
        ensure_epoch(&mut guard, epoch);
        lookup_entry(&guard, key, text).map(|e| e.galley.clone())
    });
    if let Some(g) = hit {
        return g;
    }
    let (entry, atlas_after) = build_entry(ctx, text, font_size, italic);
    let out = entry.galley.clone();
    let store_ep = with_atlas(epoch, atlas_after);
    GLYPH_CACHE.with(|c| store_entry(&mut c.borrow_mut(), store_ep, key, text, entry));
    out
}

/// Ensure every `(text, font_size, italic)` in `misses` is populated in the
/// thread-local baked-glyph cache under a single `ctx.fonts_mut` lock,
/// deduplicating repeated glyphs and returning the post-layout `CacheEpoch`.
pub(crate) fn warm_baked(
    ctx: &Context,
    mut ep: CacheEpoch,
    misses: &[(&str, f32, bool)],
) -> CacheEpoch {
    if misses.is_empty() {
        return ep;
    }
    // Deduplicate misses and filter out entries already present for `ep`.
    let mut todo: Vec<(u64, &str, f32, bool)> = Vec::with_capacity(misses.len());
    GLYPH_CACHE.with(|c| {
        let mut g = c.borrow_mut();
        ensure_epoch(&mut g, ep);
        for &(text, font_size, italic) in misses {
            let key = style_key(font_size, italic);
            if lookup_entry(&g, key, text).is_some() {
                continue;
            }
            if !todo.iter().any(|&(k, t, _, _)| k == key && t == text) {
                todo.push((key, text, font_size, italic));
            }
        }
    });
    if todo.is_empty() {
        return ep;
    }
    // Lay out all distinct missing glyphs under a single fonts lock, then read
    // the FINAL atlas size after every glyph has been rasterized.
    let (laid_out, atlas_after) = ctx.fonts_mut(|fonts| {
        let mut out = Vec::with_capacity(todo.len());
        for &(key, text, font_size, italic) in &todo {
            let galley =
                non_empty_galley(fonts.layout_job(layout_job_for(text, font_size, italic)));
            out.push((key, text, galley));
        }
        (out, fonts.font_image_size())
    });
    ep = with_atlas(ep, atlas_after);
    // Bake all templates directly against `atlas_after` and commit in one TLS borrow.
    GLYPH_CACHE.with(|c| {
        let mut guard = c.borrow_mut();
        ensure_epoch(&mut guard, ep);
        for (key, text, galley) in laid_out {
            let baked = galley
                .as_ref()
                .and_then(|g| bake_galley_template(g, atlas_after));
            store_entry(&mut guard, ep, key, text, CachedEntry { galley, baked });
        }
    });
    ep
}

/// Read-only handle into the thread-local baked glyph cache for one row pass.
pub(crate) struct BakedTable<'a>(&'a GlyphCache);

/// Direct O(1) slice view into one `(font_size, italic)` ASCII glyph table,
/// hoisted once per row to avoid scanning `cache.ascii` per cell.
#[derive(Clone, Copy)]
pub(crate) struct AsciiFast<'a>(&'a AsciiTable);

impl<'a> AsciiFast<'a> {
    #[inline]
    pub(crate) fn get(&self, byte: u8) -> Option<Option<&'a BakedGlyph>> {
        if (ASCII_START..=ASCII_END).contains(&byte) {
            self.0[(byte - ASCII_START) as usize]
                .as_ref()
                .map(|e| e.baked.as_ref())
        } else {
            None
        }
    }
}

/// Look up the hoisted ASCII fast table for `key`, if already populated.
#[inline]
pub(crate) fn ascii_table<'a>(table: &'a BakedTable<'a>, key: u64) -> Option<AsciiFast<'a>> {
    table
        .0
        .ascii
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, t)| AsciiFast(t))
}

/// Look up a cached baked glyph inside [`with_baked_table`]: `None` = cache
/// miss (needs [`warm_baked`]), `Some(None)` = cached empty glyph, `Some(Some(g))` = hit.
#[inline]
pub(crate) fn lookup_baked<'a>(
    table: &'a BakedTable<'a>,
    key: u64,
    text: &str,
) -> Option<Option<&'a BakedGlyph>> {
    lookup_entry(table.0, key, text).map(|e| e.baked.as_ref())
}

/// Run `f` with a single thread-local borrow of the baked glyph table for `ep`.
pub(crate) fn with_baked_table<R>(ep: CacheEpoch, f: impl FnOnce(&BakedTable<'_>) -> R) -> R {
    GLYPH_CACHE.with(|c| {
        {
            let mut guard = c.borrow_mut();
            ensure_epoch(&mut guard, ep);
        }
        let guard = c.borrow();
        let table = BakedTable(&guard);
        f(&table)
    })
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
