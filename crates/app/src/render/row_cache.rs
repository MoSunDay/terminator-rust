//! Per-pane layered mesh cache with direct baked-quad emission and
//! zero-allocation in-place scroll rotation.
//!
//! Three layers, three lifetimes:
//!  - static pane-fill mesh (`pane_bg`): feathered pane fill rebuilt only on
//!    `StyleKey` change;
//!  - per-row cell-background layer (`bg_rows`): pixel-snapped unfeathered
//!    horizontal quads with exact right/bottom pane-edge bleed, skipped on
//!    text-only edits via `Frame::bg_hash` and rotated/Y-shifted in-place on
//!    terminal scroll;
//!  - per-row ink layer (`rows`): baked directly into screen coordinates in a
//!    single TLS borrow with hoisted ASCII lookup, rotated and Y-shifted
//!    in-place via `Arc::make_mut` on scroll so steady-state scrolling does
//!    zero heap allocations and rebuilds only newly exposed rows;
//!  - cursor overlay: uncached, appended into the shared shape batch.
//!
//! Pure data + free-standing functions over plain structs (repo style).

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Context, Painter};
use layout_tree::PaneId;

pub use self::mesh::BakeKey;
use crate::render::grid::{self, DrawArgs};
use crate::render::ink;
use crate::state::CellSize;

mod bg_direct;
mod direct;
mod mesh;

/// Pane-level style identity of a paint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StyleKey {
    pub rect: egui::Rect,
    pub cell: CellSize,
    pub font_size: f32,
    pub fill_alpha: f32,
    pub blink_on: bool,
    pub pixels_per_point: f32,
    pub bake: BakeKey,
    pub default_fg: vt_pane::term::Color,
    pub default_bg: vt_pane::term::Color,
    pub selection_bg: theme::Rgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BgKey {
    Hash(u64),
    Gen(u64),
}

#[derive(Debug, Default)]
struct BgRowEntry {
    built: bool,
    hash: u64,
    bleed_bottom: bool,
    has_quads: bool,
    mesh: Option<Arc<egui::epaint::Mesh>>,
}

#[derive(Debug, Default)]
struct RowEntry {
    built: bool,
    gen: u64,
    hole: Option<u16>,
    hash: Option<u64>,
    meshes: Vec<Arc<egui::epaint::Mesh>>,
}

struct PaneEntry {
    style: StyleKey,
    pane_bg: Option<Arc<egui::epaint::Mesh>>,
    bg_rows: Vec<BgRowEntry>,
    bg_key: Option<BgKey>,
    rows: Vec<RowEntry>,
    used: u64,
}

impl PaneEntry {
    fn new(style: StyleKey) -> Self {
        Self {
            style,
            pane_bg: None,
            bg_rows: Vec::new(),
            bg_key: None,
            rows: Vec::new(),
            used: 0,
        }
    }
}

/// Detect uniform vertical scroll shift between cached rows and `cur_hashes`.
/// Positive `k` = scrolled up by `k` rows (`cur[y] == prev[y + k]`);
/// negative `k` = scrolled down by `-k` rows (`cur[y] == prev[y + k]`).
fn detect_scroll_shift(prev: &[RowEntry], cur_hashes: &[u64]) -> isize {
    let n = prev.len();
    if n < 3 || cur_hashes.len() != n {
        return 0;
    }
    let stride0 = (n / 8).max(1);
    let mut sample0 = 0usize;
    let mut match0 = 0usize;
    let mut y = 0usize;
    while y < n {
        let h = cur_hashes[y];
        if h != 0 {
            sample0 += 1;
            if prev[y].built && prev[y].hash == Some(h) {
                match0 += 1;
            }
        }
        y += stride0;
    }
    if sample0 == 0 || match0 * 2 >= sample0 {
        return 0;
    }

    const CANDIDATES: [isize; 32] = [
        1, -1, 2, -2, 3, -3, 4, -4, 5, -5, 6, -6, 7, -7, 8, -8, 9, -9, 10, -10, 12, -12, 15, -15,
        16, -16, 20, -20, 24, -24, 30, -30,
    ];
    let half = (n / 2) as isize;
    let page = (n.saturating_sub(1)) as isize;
    let extra = [half, -half, page, -page];
    let mut best_k = 0isize;
    let mut best_hits = match0;
    for k in CANDIDATES.into_iter().chain(extra) {
        let abs = k.unsigned_abs();
        if abs == 0 || abs >= n {
            continue;
        }
        let overlap = n - abs;
        let stride = (overlap / 8).max(1);
        let y_start = if k > 0 { 0 } else { abs };
        let y_end = if k > 0 { n - abs } else { n };
        let mut hits = 0usize;
        let mut cur_y = y_start;
        while cur_y < y_end {
            let h = cur_hashes[cur_y];
            let old_y = (cur_y as isize + k) as usize;
            if h != 0 && prev[old_y].built && prev[old_y].hash == Some(h) {
                hits += 1;
            }
            cur_y += stride;
        }
        if hits >= 2 && hits > best_hits {
            best_hits = hits;
            best_k = k;
        }
    }
    best_k
}

fn rotate_rows(rows: &mut [RowEntry], delta: isize) {
    let n = rows.len();
    let k = delta.unsigned_abs();
    if k == 0 || k >= n {
        return;
    }
    if delta > 0 {
        rows.rotate_left(k);
        for e in &mut rows[(n - k)..n] {
            e.built = false;
            e.hash = None;
        }
    } else {
        rows.rotate_right(k);
        for e in &mut rows[0..k] {
            e.built = false;
            e.hash = None;
        }
    }
}

fn rotate_bg_rows(rows: &mut [BgRowEntry], delta: isize) {
    let n = rows.len();
    let k = delta.unsigned_abs();
    if k == 0 || k >= n {
        return;
    }
    if delta > 0 {
        rows.rotate_left(k);
        for e in &mut rows[(n - k)..n] {
            e.built = false;
            e.hash = 0;
        }
    } else {
        rows.rotate_right(k);
        for e in &mut rows[0..k] {
            e.built = false;
            e.hash = 0;
        }
    }
}

/// Layer cache per pane id, valid for the process lifetime.
#[derive(Default)]
pub struct Cache {
    map: HashMap<PaneId, PaneEntry>,
    frame: u64,
    atlas: Option<[usize; 2]>,
    ctx_id: Option<u64>,
    scratch_shapes: Vec<egui::Shape>,
    /// Monotonic rebuild counters (tests, future frame-stats plumbing).
    pub(crate) row_builds: u64,
    pub(crate) bg_builds: u64,
}

impl Cache {
    /// Paint a pane's layers through `painter`, rebuilding only what moved.
    pub fn paint(
        &mut self,
        ctx: &Context,
        painter: &Painter,
        pane: PaneId,
        style: StyleKey,
        frame_gen: u64,
        a: &DrawArgs<'_>,
    ) {
        let mut bake = style.bake;
        if self.atlas.is_some_and(|prev| prev != bake.atlas_size) {
            crate::render::cadence::request_soon_single_pass(ctx);
        }
        self.atlas = Some(bake.atlas_size);

        let ctx_id = *self.ctx_id.get_or_insert_with(|| ink::ctx_id(ctx));
        let mut ep = ink::epoch_from_parts(
            ctx_id,
            style.pixels_per_point,
            bake.atlas_size,
            bake.options.round_text_to_pixels,
        );

        let fr = a.fr;
        let now = self.frame;
        let e = self
            .map
            .entry(pane)
            .or_insert_with(|| PaneEntry::new(style));
        e.used = now;
        let mut style_reset = false;
        if e.style != style {
            e.style = style;
            e.pane_bg = None;
            e.bg_rows.clear();
            e.bg_key = None;
            e.rows.clear();
            style_reset = true;
        }

        let n_rows = usize::from(fr.rows);
        if e.rows.len() != n_rows {
            e.rows.resize_with(n_rows, RowEntry::default);
        }
        if e.bg_rows.len() != n_rows {
            e.bg_rows.resize_with(n_rows, BgRowEntry::default);
            e.bg_key = None;
        }

        // Detect uniform vertical scroll ONCE for both bg and ink layers.
        let delta = if style_reset {
            0
        } else {
            detect_scroll_shift(&e.rows, &fr.row_hashes)
        };
        let rotated_dy = -(delta as f32) * style.cell.h;
        if delta != 0 {
            rotate_rows(&mut e.rows, delta);
        }

        let shapes = &mut self.scratch_shapes;
        shapes.clear();
        shapes.reserve(1 + n_rows * 2 + 5);

        // 1. Static pane fill mesh (rebuilt only on StyleKey change).
        let mut bg_changed = false;
        if e.pane_bg.is_none() {
            e.pane_bg = bg_direct::bake_pane_bg(style.rect, style.pixels_per_point, bake, a);
            bg_changed = true;
        }
        if let Some(m) = &e.pane_bg {
            shapes.push(egui::Shape::Mesh(m.clone()));
        }

        // 2. Per-row cell background layer (skipped on text-only edits via bg_hash).
        let want_bg = if fr.bg_hash != 0 {
            BgKey::Hash(fr.bg_hash)
        } else {
            BgKey::Gen(frame_gen)
        };
        if e.bg_key != Some(want_bg) {
            if delta != 0 && fr.bg_hash != 0 {
                rotate_bg_rows(&mut e.bg_rows, delta);
            }
            let grid_bottom = style.rect.min.y + (n_rows as f32) * style.cell.h;
            let has_bottom_rem = style.rect.bottom() > grid_bottom + 0.01;
            let round_rects = bake.options.round_rects_to_pixels;
            for (y, entry) in e.bg_rows.iter_mut().enumerate().take(n_rows) {
                let want_bleed = has_bottom_rem && y + 1 == n_rows;
                let bhash = if fr.bg_hash != 0 {
                    fr.bg_hashes.get(y).copied().unwrap_or(0)
                } else {
                    0
                };
                let same = entry.built
                    && bhash != 0
                    && entry.hash == bhash
                    && entry.bleed_bottom == want_bleed;
                if same {
                    if delta != 0 && entry.has_quads {
                        bg_direct::shift_bg_mesh_y(&mut entry.mesh, rotated_dy);
                    }
                } else {
                    entry.has_quads = bg_direct::bake_bg_row_into(
                        style.rect,
                        y,
                        want_bleed,
                        style.pixels_per_point,
                        round_rects,
                        a,
                        &mut entry.mesh,
                    );
                    entry.built = true;
                    entry.hash = bhash;
                    entry.bleed_bottom = want_bleed;
                }
            }
            e.bg_key = Some(want_bg);
            bg_changed = true;
        }
        if bg_changed {
            self.bg_builds += 1;
        }
        for entry in e.bg_rows.iter().take(n_rows) {
            if entry.has_quads {
                if let Some(m) = &entry.mesh {
                    shapes.push(egui::Shape::Mesh(m.clone()));
                }
            }
        }

        // 3. Per-row ink layer + cursor overlay: if any row or the cursor
        // grows the font atlas mid-paint, roll back `shapes` to `ink_start`
        // and re-bake `0..n_rows` against the FINAL atlas size so earlier rows
        // never display 2x-corrupted UVs on the growth frame.
        let at = grid::cursor_cell(fr);
        let ink_start = shapes.len();
        let mut active_delta = delta;
        for _atlas_pass in 0..3 {
            let pre_real_atlas = ctx.fonts(|f| f.font_image_size());
            let mut grew_mid_pass = false;
            for (y, entry) in e.rows.iter_mut().enumerate().take(n_rows) {
                let hole = match at {
                    Some((cx, cy)) if usize::from(cy) == y => Some(cx),
                    _ => None,
                };
                let gen = fr.row_gens.get(y).copied().unwrap_or(frame_gen);
                let rhash = fr.row_hashes.get(y).copied().filter(|&h| h != 0);
                let same_in_place = if active_delta != 0 {
                    entry.built && entry.hole == hole && rhash.is_some() && entry.hash == rhash
                } else {
                    entry.built
                        && entry.hole == hole
                        && match rhash {
                            Some(h) => entry.hash == Some(h),
                            None => entry.gen == gen,
                        }
                };
                if same_in_place {
                    if active_delta != 0 {
                        direct::shift_meshes_y_in_place(&mut entry.meshes, rotated_dy);
                    }
                    entry.gen = gen;
                } else {
                    let row_before_atlas = bake.atlas_size;
                    let (next_ep, next_bake) = direct::bake_row_into(
                        ctx,
                        style.rect,
                        y,
                        hole,
                        style.pixels_per_point,
                        ep,
                        bake,
                        a,
                        &mut entry.meshes,
                    );
                    ep = next_ep;
                    bake = next_bake;
                    self.row_builds += 1;
                    entry.built = true;
                    entry.gen = gen;
                    entry.hole = hole;
                    entry.hash = rhash;
                    if bake.atlas_size != row_before_atlas && bake.atlas_size != pre_real_atlas {
                        grew_mid_pass = true;
                    }
                }
                for m in &entry.meshes {
                    shapes.push(egui::Shape::Mesh(m.clone()));
                }
            }

            // 4. Cursor overlay: never cached, appended into the same painter batch.
            grid::cursor_shapes_into(ctx, ep, style.rect, a, shapes);
            let post_atlas = ctx.fonts(|f| f.font_image_size());
            if !grew_mid_pass && post_atlas == pre_real_atlas {
                break;
            }
            // Real atlas grew during rows or cursor layout: invalidate cached row UVs
            // from the pre-growth size and re-bake against `post_atlas`.
            bake.atlas_size = post_atlas;
            ep = ink::with_atlas(ep, post_atlas);
            shapes.truncate(ink_start);
            for entry in e.rows.iter_mut().take(n_rows) {
                entry.built = false;
            }
            active_delta = 0;
        }

        if bake.atlas_size != style.bake.atlas_size {
            self.atlas = Some(bake.atlas_size);
            crate::render::cadence::request_soon_single_pass(ctx);
        }

        painter.extend(shapes.drain(..));
    }

    /// Advance the frame stamp, catch atlas growth, and prune stale panes.
    pub fn end_frame(&mut self, ctx: &Context) {
        let now = ctx.fonts(|f| f.font_image_size());
        if self.atlas.is_some_and(|prev| prev != now) {
            crate::render::cadence::request_soon_single_pass(ctx);
        }
        self.atlas = Some(now);
        self.frame = self.frame.wrapping_add(1);
        let prev = self.frame.wrapping_sub(1);
        self.map.retain(|_, e| e.used >= prev);
    }
}

#[cfg(test)]
#[path = "row_cache/tests.rs"]
mod tests;
