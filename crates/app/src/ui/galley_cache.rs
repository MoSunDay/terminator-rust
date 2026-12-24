//! Bounded thread-local `Arc<Galley>` cache for chrome UI labels (tab chips,
//! pane headers, badges, icon glyphs).
//!
//! All cached galleys are laid out once with `Color32::PLACEHOLDER` so a single
//! entry serves every color state via `Painter::galley(pos, galley, color)`.
//! Because epaint `Galley` stores unnormalized pixel atlas coordinates (which
//! remain valid across vertical font-atlas growth), `ChromeEpoch` keys only on
//! `(ctx_id, ppp_bits)` — zero thrash when CJK glyphs grow the atlas and zero
//! `ctx.fonts` RwLock per strip. A contiguous positional batch fast-path caches
//! `Arc<[Arc<Galley>]>` for stable tab/header strips (0 hashing, 0 HashMap
//! probes, 1 atomic refcount bump instead of 2N). Pure data + free functions.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

use egui::{Align2, Color32, Context, FontFamily, FontId, Galley, Painter, Pos2, Rect, Vec2};

use crate::render::ink;

const MAX_ENTRIES: usize = 256;

#[derive(Default)]
struct FxHasher(u64);

impl FxHasher {
    const K: u64 = 0x517cc1b727220a95;

    #[inline]
    fn add_word(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let word = u64::from_ne_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            self.add_word(word);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let word = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            self.add_word(u64::from(word));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let word = u16::from_ne_bytes([bytes[0], bytes[1]]);
            self.add_word(u64::from(word));
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add_word(u64::from(b));
        }
    }
}

type FastMap = HashMap<String, Arc<Galley>, BuildHasherDefault<FxHasher>>;

/// Epoch identifying when cached chrome galleys remain valid.
/// Unnormalized `Galley` pixel UVs survive vertical atlas growth, so only
/// `(ctx_id, ppp_bits)` invalidates cached chrome galleys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChromeEpoch {
    ctx_id: u64,
    ppp_bits: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FontKey {
    family: u8,
    size_bits: u32,
}

struct BatchSlot {
    fk: FontKey,
    joined: String,
    ends: Vec<usize>,
    galleys: Arc<[Arc<Galley>]>,
}

struct ChromeGalleyCache {
    epoch: Option<ChromeEpoch>,
    buckets: Vec<(FontKey, FastMap)>,
    len: usize,
    last_batch: Option<BatchSlot>,
}

thread_local! {
    static CACHE: RefCell<ChromeGalleyCache> = const {
        RefCell::new(ChromeGalleyCache {
            epoch: None,
            buckets: Vec::new(),
            len: 0,
            last_batch: None,
        })
    };
}

#[inline]
fn font_key(font: &FontId) -> Option<FontKey> {
    let family = match &font.family {
        FontFamily::Proportional => 0,
        FontFamily::Monospace => 1,
        FontFamily::Name(_) => return None,
    };
    Some(FontKey {
        family,
        size_bits: font.size.to_bits(),
    })
}

#[inline]
fn ensure_epoch(cache: &mut ChromeGalleyCache, ep: ChromeEpoch) {
    if cache.epoch != Some(ep) {
        cache.epoch = Some(ep);
        cache.buckets.clear();
        cache.len = 0;
        cache.last_batch = None;
    }
}

/// Snapshot the chrome galley cache epoch once per pass/strip (no fonts lock).
pub fn epoch(ctx: &Context) -> ChromeEpoch {
    ChromeEpoch {
        ctx_id: ink::ctx_id(ctx),
        ppp_bits: ctx.pixels_per_point().to_bits(),
    }
}

#[inline]
fn batch_matches<S: AsRef<str>>(slot: &BatchSlot, fk: FontKey, texts: &[S]) -> bool {
    if slot.fk != fk || slot.ends.len() != texts.len() {
        return false;
    }
    let joined = slot.joined.as_bytes();
    let mut start = 0usize;
    for (s, &end) in texts.iter().zip(slot.ends.iter()) {
        if s.as_ref().as_bytes() != &joined[start..end] {
            return false;
        }
        start = end;
    }
    true
}

#[inline]
fn lookup_fast(
    cache: &ChromeGalleyCache,
    ep: ChromeEpoch,
    fk: FontKey,
    text: &str,
) -> Option<Arc<Galley>> {
    if cache.epoch != Some(ep) {
        return None;
    }
    cache
        .buckets
        .iter()
        .find(|(k, _)| *k == fk)
        .and_then(|(_, map)| map.get(text).cloned())
}

fn insert_entry_in(
    guard: &mut ChromeGalleyCache,
    ep: ChromeEpoch,
    fk: FontKey,
    text: &str,
    galley: Arc<Galley>,
) {
    ensure_epoch(guard, ep);
    if guard.len >= MAX_ENTRIES {
        guard.buckets.clear();
        guard.len = 0;
    }
    if let Some((_, map)) = guard.buckets.iter_mut().find(|(k, _)| *k == fk) {
        if map.insert(text.to_owned(), galley).is_none() {
            guard.len += 1;
        }
    } else {
        let mut map: FastMap = HashMap::with_capacity_and_hasher(32, Default::default());
        map.insert(text.to_owned(), galley);
        guard.buckets.push((fk, map));
        guard.len += 1;
    }
}

/// Look up or lay out a color-independent single-line chrome galley using a
/// caller-hoisted [`ChromeEpoch`] (zero `Context` locks and zero allocations on
/// cache hit).
pub fn layout_no_wrap_with_epoch(
    ctx: &Context,
    ep: ChromeEpoch,
    text: &str,
    font: FontId,
) -> Arc<Galley> {
    let Some(fk) = font_key(&font) else {
        return ctx.fonts_mut(|f| f.layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER));
    };
    if let Some(galley) = CACHE.with(|c| lookup_fast(&c.borrow(), ep, fk, text)) {
        return galley;
    }
    let galley = ctx.fonts_mut(|f| f.layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER));
    CACHE.with(|c| insert_entry_in(&mut c.borrow_mut(), ep, fk, text, galley.clone()));
    galley
}

/// Resolve an ordered slice of chrome labels into a shared `Arc<[Arc<Galley>]>`.
/// Steady-state frames with unchanged labels hit the contiguous positional batch
/// slot in 0 hashes, 0 HashMap probes, and 1 single atomic refcount bump.
pub fn layout_batch_arc_with_epoch<S: AsRef<str>>(
    ctx: &Context,
    ep: ChromeEpoch,
    font: FontId,
    texts: &[S],
) -> Arc<[Arc<Galley>]> {
    if texts.is_empty() {
        return Arc::from([]);
    }
    let Some(fk) = font_key(&font) else {
        let vec: Vec<Arc<Galley>> = ctx.fonts_mut(|f| {
            texts
                .iter()
                .map(|s| {
                    f.layout_no_wrap(s.as_ref().to_owned(), font.clone(), Color32::PLACEHOLDER)
                })
                .collect()
        });
        return Arc::from(vec);
    };

    // Level-1 fast path: contiguous positional batch slot (0 hashing, 1 atomic bump).
    let fast_hit = CACHE.with(|c| {
        let guard = c.borrow();
        if guard.epoch != Some(ep) {
            return None;
        }
        guard
            .last_batch
            .as_ref()
            .filter(|slot| batch_matches(slot, fk, texts))
            .map(|slot| Arc::clone(&slot.galleys))
    });
    if let Some(hit) = fast_hit {
        return hit;
    }

    // Level-2: resolve hits from HashMap and collect only missing indices (never
    // discard already-found hits on a partial miss).
    let mut resolved: Vec<Option<Arc<Galley>>> = vec![None; texts.len()];
    let mut missing: Vec<usize> = Vec::new();
    CACHE.with(|c| {
        let guard = c.borrow();
        if guard.epoch == Some(ep) {
            if let Some((_, map)) = guard.buckets.iter().find(|(k, _)| *k == fk) {
                for (i, s) in texts.iter().enumerate() {
                    if let Some(g) = map.get(s.as_ref()) {
                        resolved[i] = Some(Arc::clone(g));
                    } else {
                        missing.push(i);
                    }
                }
                return;
            }
        }
        missing.extend(0..texts.len());
    });

    if !missing.is_empty() {
        let built: Vec<(usize, Arc<Galley>)> = ctx.fonts_mut(|f| {
            missing
                .iter()
                .map(|&i| {
                    let g = f.layout_no_wrap(
                        texts[i].as_ref().to_owned(),
                        font.clone(),
                        Color32::PLACEHOLDER,
                    );
                    (i, g)
                })
                .collect()
        });
        CACHE.with(|c| {
            let mut guard = c.borrow_mut();
            for (i, g) in built {
                insert_entry_in(&mut guard, ep, fk, texts[i].as_ref(), Arc::clone(&g));
                resolved[i] = Some(g);
            }
        });
    }

    let galleys: Arc<[Arc<Galley>]> = resolved.into_iter().flatten().collect::<Vec<_>>().into();

    // Update contiguous batch slot for subsequent frames.
    let total_bytes: usize = texts.iter().map(|s| s.as_ref().len()).sum();
    let mut joined = String::with_capacity(total_bytes);
    let mut ends = Vec::with_capacity(texts.len());
    for s in texts {
        joined.push_str(s.as_ref());
        ends.push(joined.len());
    }
    CACHE.with(|c| {
        let mut guard = c.borrow_mut();
        ensure_epoch(&mut guard, ep);
        guard.last_batch = Some(BatchSlot {
            fk,
            joined,
            ends,
            galleys: Arc::clone(&galleys),
        });
    });
    galleys
}

/// Batch-resolve a slice of labels into caller-owned `out` (compatibility helper).
#[allow(dead_code)]
pub fn layout_batch_with_epoch<S: AsRef<str>>(
    ctx: &Context,
    ep: ChromeEpoch,
    font: FontId,
    texts: &[S],
    out: &mut Vec<Arc<Galley>>,
) {
    let arc = layout_batch_arc_with_epoch(ctx, ep, font, texts);
    out.clear();
    out.extend(arc.iter().cloned());
}

/// Convenience wrapper when the caller paints a single label without hoisting
/// [`epoch`].
pub fn layout_no_wrap(ctx: &Context, text: &str, font: FontId) -> Arc<Galley> {
    layout_no_wrap_with_epoch(ctx, epoch(ctx), text, font)
}

/// Paint aligned single-line chrome text through the galley cache, matching
/// `Painter::text` alignment semantics while avoiding per-frame font shaping.
pub fn paint_text_with_epoch(
    painter: &Painter,
    ep: ChromeEpoch,
    pos: Pos2,
    align: Align2,
    text: &str,
    font: FontId,
    color: Color32,
) {
    let galley = layout_no_wrap_with_epoch(painter.ctx(), ep, text, font);
    let rect = align.align_size_within_rect(galley.size(), Rect::from_min_size(pos, Vec2::ZERO));
    painter.galley(rect.min, galley, color);
}

/// Paint aligned single-line chrome text through the galley cache.
pub fn paint_text(
    painter: &Painter,
    pos: Pos2,
    align: Align2,
    text: &str,
    font: FontId,
    color: Color32,
) {
    let ep = epoch(painter.ctx());
    paint_text_with_epoch(painter, ep, pos, align, text, font, color);
}

#[cfg(test)]
#[path = "galley_cache_tests.rs"]
mod tests;
