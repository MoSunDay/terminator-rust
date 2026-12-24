//! Plain-data render snapshots and terminal glue helpers.
//!
//! The UI layer never touches libghostty types directly; it consumes
//! [`Frame`] values produced from a render-state snapshot.

mod cell_ffi;
mod cell_text;
mod rows;

pub use cell_text::CellText;
pub use rows::{FrameRows, RowCells};

use libghostty_vt::ffi;
use libghostty_vt::render::{
    CellIteration, CellIterator, Dirty, RenderState, RowIteration, RowIterator, Snapshot,
};
use libghostty_vt::screen::{CellContentTag, CellWide};
use libghostty_vt::style::RgbColor;
use libghostty_vt::Terminal;

/// One grid cell, fully resolved to plain data.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CellData {
    /// Grapheme text stored inline up to 14 UTF-8 bytes (0 heap allocs for
    /// ASCII, CJK, symbols, and emojis).
    pub text: CellText,
    /// Cell-wide (double-width CJK etc.): wide cells are followed by
    /// a trailing empty cell; renderers should skip the tail.
    pub wide: bool,
    /// Explicit fg color if any (already palette-resolved by libghostty).
    pub fg: Option<Color>,
    /// Explicit bg color if any.
    pub bg: Option<Color>,
    pub bold: bool,
    pub italic: bool,
    pub faint: bool,
    pub blink: bool,
    pub invisible: bool,
    pub inverse: bool,
    pub underline: bool,
    pub strikethrough: bool,
    /// Inside the terminal's active selection (render as highlighted).
    pub selected: bool,
}

/// Plain RGB color, independent of libghostty.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl From<RgbColor> for Color {
    #[inline]
    fn from(c: RgbColor) -> Self {
        Color {
            r: c.r,
            g: c.g,
            b: c.b,
        }
    }
}

impl From<Color> for RgbColor {
    #[inline]
    fn from(c: Color) -> Self {
        RgbColor {
            r: c.r,
            g: c.g,
            b: c.b,
        }
    }
}

/// Cursor position/visibility in the frame.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameCursor {
    pub x: u16,
    pub y: u16,
    pub visible: bool,
    /// The cursor has filled the last cell; wrapping still depends on DECAWM.
    pub pending_wrap: bool,
    /// DECAWM: wide input with too little space also wraps before writing.
    pub autowrap: bool,
}

/// A full render snapshot: everything needed to draw one frame.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Frame {
    pub cols: u16,
    pub rows: u16,
    pub cursor: FrameCursor,
    /// Effective defaults, including OSC overrides, for cells without explicit colors.
    pub default_fg: Color,
    pub default_bg: Color,
    pub cursor_color: Option<Color>,
    pub cells: FrameRows,
    /// Some cell carries the blink attribute: the renderer must keep
    /// scheduling blink edges for this pane even without new output.
    pub has_blink: bool,
    /// Per-row generation, bumped exactly when that row's cells were
    /// rewritten (dirty-row patch, full rebuild or defensive blanking).
    pub row_gens: Vec<u64>,
    /// Per-row flag indicating whether any cell in that viewport row is
    /// currently selected, so selection-span invalidation stays exact across
    /// scrolls, resizes, and multi-line soft-wrapped selections.
    pub row_has_selection: Vec<bool>,
    /// Per-row 64-bit content hash (text + style + colors + selection) enabling
    /// content-addressed row-mesh reuse across 1-line terminal scrolls.
    pub row_hashes: Vec<u64>,
    /// Per-row 64-bit background hash (only fields affecting `bg_runs`).
    pub bg_hashes: Vec<u64>,
    /// Per-row soft-wrap flags and hyperlink hint (cached from `raw_row` during
    /// snapshot so `links::at_frame` scans wrapped URLs with zero FFI).
    pub row_wrapped: Vec<bool>,
    pub row_wrap_cont: Vec<bool>,
    pub row_has_hyperlink: Vec<bool>,
    /// Frame-level background hash folded from `bg_hashes` + frame defaults:
    /// lets the renderer skip `bg_runs` entirely on text-only edits.
    pub bg_hash: u64,
}

impl Frame {
    /// Exact inclusive `(min_y, max_y)` viewport row span containing at least
    /// one selected cell, or `None` when no cell is selected.
    pub fn selection_span(&self) -> Option<(u32, u32)> {
        let first = self.row_has_selection.iter().position(|&s| s)?;
        let last = self.row_has_selection.iter().rposition(|&s| s)?;
        Some((first as u32, last as u32))
    }
}

#[derive(Clone, Copy, Default)]
struct ResolvedStyle {
    fg: Option<Color>,
    bg: Option<Color>,
    bold: bool,
    italic: bool,
    faint: bool,
    blink: bool,
    invisible: bool,
    inverse: bool,
    underline: bool,
    strikethrough: bool,
}

const FX_K: u64 = 0x517c_c1b7_2722_0a95;

#[inline]
fn fx_mix(h: u64, v: u64) -> u64 {
    (h.rotate_left(5) ^ v).wrapping_mul(FX_K)
}

#[inline]
fn color_u32(c: Option<Color>) -> u32 {
    match c {
        Some(c) => (1 << 24) | (u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b),
        None => 0,
    }
}

#[inline]
fn cell_flags_u16(c: &CellData) -> u16 {
    u16::from(c.wide)
        | (u16::from(c.bold) << 1)
        | (u16::from(c.italic) << 2)
        | (u16::from(c.faint) << 3)
        | (u16::from(c.blink) << 4)
        | (u16::from(c.invisible) << 5)
        | (u16::from(c.inverse) << 6)
        | (u16::from(c.underline) << 7)
        | (u16::from(c.strikethrough) << 8)
        | (u16::from(c.selected) << 9)
}

#[inline]
fn hash_cell(row_h: u64, bg_h: u64, c: &CellData) -> (u64, u64) {
    let flags = cell_flags_u16(c);
    let fg_u = color_u32(c.fg);
    let bg_u = color_u32(c.bg);
    let mut rh = fx_mix(row_h, (u64::from(fg_u) << 32) | u64::from(bg_u));
    rh = fx_mix(rh, u64::from(flags));
    rh = c.text.hash_into(rh, FX_K);
    let bh = if bg_u != 0 || c.selected || c.inverse || c.wide {
        let bg_flags =
            u64::from(c.wide) | (u64::from(c.selected) << 1) | (u64::from(c.inverse) << 2);
        let inv_fg = if c.inverse { u64::from(fg_u) } else { 0 };
        fx_mix(bg_h, (u64::from(bg_u) << 32) | (inv_fg << 3) | bg_flags)
    } else {
        fx_mix(bg_h, 0)
    };
    (rh, bh)
}

/// Recompute `row_hashes`, `bg_hashes`, and `bg_hash` for a row slice.
pub fn hash_row(row: &[CellData]) -> (u64, u64) {
    let mut rh = 0x9e37_79b9_7f4a_7c15u64 ^ (row.len() as u64);
    let mut bh = 0xc2b2_ae3d_27d4_eb4fu64 ^ (row.len() as u64);
    for c in row {
        let (nr, nb) = hash_cell(rh, bh, c);
        rh = nr;
        bh = nb;
    }
    (rh, bh)
}

/// Fold `frame.bg_hashes` + frame defaults into `frame.bg_hash`.
pub fn fold_frame_bg_hash(frame: &mut Frame) {
    let mut h = fx_mix(
        u64::from(frame.cols) | (u64::from(frame.rows) << 16),
        (u64::from(color_u32(Some(frame.default_fg))) << 32)
            | u64::from(color_u32(Some(frame.default_bg))),
    );
    for &bh in &frame.bg_hashes {
        h = fx_mix(h, bh);
    }
    frame.bg_hash = h;
}

/// Populate `row_hashes`, `bg_hashes`, and `bg_hash` for a manually constructed
/// `Frame` (tests & benchmarks).
pub fn refresh_hashes(frame: &mut Frame) {
    frame.row_hashes.resize(frame.cells.len(), 0);
    frame.bg_hashes.resize(frame.cells.len(), 0);
    for (y, row) in frame.cells.iter().enumerate() {
        let (rh, bh) = hash_row(row);
        frame.row_hashes[y] = rh;
        frame.bg_hashes[y] = bh;
    }
    fold_frame_bg_hash(frame);
}

#[inline]
fn reset_cell(out: &mut CellData) {
    *out = CellData::default();
}

#[inline]
fn apply_style(out: &mut CellData, st: ResolvedStyle) {
    out.fg = st.fg;
    out.bg = st.bg;
    out.bold = st.bold;
    out.italic = st.italic;
    out.faint = st.faint;
    out.blink = st.blink;
    out.invisible = st.invisible;
    out.inverse = st.inverse;
    out.underline = st.underline;
    out.strikethrough = st.strikethrough;
}

#[inline]
fn fetch_resolved_style(cell: &CellIteration<'_, '_>, palette: &[RgbColor; 256]) -> ResolvedStyle {
    // Single FFI call (`cell.style()`): fg/bg are resolved directly from the
    // snapshot palette, eliminating two extra per-style-miss FFI calls.
    let Ok(style) = cell.style() else {
        return ResolvedStyle::default();
    };
    ResolvedStyle {
        fg: cell_ffi::resolve_style_color(style.fg_color, palette),
        bg: cell_ffi::resolve_style_color(style.bg_color, palette),
        bold: style.bold,
        italic: style.italic,
        faint: style.faint,
        blink: style.blink,
        invisible: style.invisible,
        inverse: style.inverse,
        underline: !matches!(style.underline, libghostty_vt::style::Underline::None),
        strikethrough: style.strikethrough,
    }
}

const STYLE_CACHE_SLOTS: usize = 8;

#[inline]
fn lookup_style_cached(
    last_style: &mut (u16, ResolvedStyle),
    cache: &mut [(u16, ResolvedStyle); STYLE_CACHE_SLOTS],
    next_slot: &mut usize,
    sid: u16,
    cell: &CellIteration<'_, '_>,
    palette: &[RgbColor; 256],
) -> ResolvedStyle {
    if sid == 0 {
        return ResolvedStyle::default();
    }
    if last_style.0 == sid {
        return last_style.1;
    }
    for &(cached_sid, st) in cache.iter() {
        if cached_sid == sid {
            *last_style = (sid, st);
            return st;
        }
    }
    let st = fetch_resolved_style(cell, palette);
    let slot = *next_slot;
    cache[slot] = (sid, st);
    *next_slot = (slot + 1) & (STYLE_CACHE_SLOTS - 1);
    *last_style = (sid, st);
    st
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn cell_data_into(
    cell: &CellIteration<'_, '_>,
    out: &mut CellData,
    selected: bool,
    row_styled: bool,
    palette: &[RgbColor; 256],
    raw_cache: &mut [(u64, u16, u16); 128],
    row_stamp: u16,
    col_x: usize,
    prev_cells: &[CellData],
    last_style: &mut (u16, ResolvedStyle),
    style_cache: &mut [(u16, ResolvedStyle); STYLE_CACHE_SLOTS],
    style_next: &mut usize,
    grapheme_scratch: &mut String,
) {
    let Ok(raw) = cell.raw_cell() else {
        reset_cell(out);
        out.selected = selected;
        return;
    };
    let raw_u64 = cell_ffi::cell_as_u64(raw);
    let slot = (raw_u64.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 57) as usize;
    let cached = raw_cache[slot];
    if cached.1 == row_stamp && cached.0 == raw_u64 {
        if let Some(prev) = prev_cells.get(usize::from(cached.2)) {
            *out = prev.clone();
            out.selected = selected;
            return;
        }
    }
    let Some((tag, cp, wide_raw, sid)) = cell_ffi::cell_multi(raw) else {
        // Fallback to safe individual getters if batched query fails.
        reset_cell(out);
        out.selected = selected;
        let tag = raw.content_tag().unwrap_or(CellContentTag::Codepoint);
        if tag == CellContentTag::Codepoint {
            let cp = raw.codepoint().unwrap_or(0);
            if let Some(ch) = (cp != 0).then(|| char::from_u32(cp)).flatten() {
                out.text.set_char(ch);
            }
            if cp >= 0x80 {
                out.wide = matches!(raw.wide(), Ok(CellWide::Wide));
            }
        }
        if row_styled && raw.has_styling().unwrap_or(false) {
            apply_style(out, fetch_resolved_style(cell, palette));
        }
        return;
    };

    let cacheable = match tag {
        ffi::CellContentTag::CODEPOINT => {
            let st = if row_styled && sid != 0 {
                lookup_style_cached(last_style, style_cache, style_next, sid, cell, palette)
            } else {
                ResolvedStyle::default()
            };
            let text = if cp == 0 {
                CellText::EMPTY
            } else if cp < 0x80 {
                CellText::from_char(cp as u8 as char)
            } else {
                char::from_u32(cp).map_or(CellText::EMPTY, CellText::from_char)
            };
            *out = CellData {
                text,
                wide: cp >= 0x80 && wide_raw == ffi::CellWide::WIDE,
                fg: st.fg,
                bg: st.bg,
                bold: st.bold,
                italic: st.italic,
                faint: st.faint,
                blink: st.blink,
                invisible: st.invisible,
                inverse: st.inverse,
                underline: st.underline,
                strikethrough: st.strikethrough,
                selected,
            };
            true
        }
        ffi::CellContentTag::CODEPOINT_GRAPHEME => {
            let st = if row_styled && sid != 0 {
                lookup_style_cached(last_style, style_cache, style_next, sid, cell, palette)
            } else {
                ResolvedStyle::default()
            };
            grapheme_scratch.clear();
            let _ = cell.graphemes_utf8(grapheme_scratch);
            let mut text = CellText::EMPTY;
            text.set_str(grapheme_scratch);
            *out = CellData {
                text,
                wide: wide_raw == ffi::CellWide::WIDE,
                fg: st.fg,
                bg: st.bg,
                bold: st.bold,
                italic: st.italic,
                faint: st.faint,
                blink: st.blink,
                invisible: st.invisible,
                inverse: st.inverse,
                underline: st.underline,
                strikethrough: st.strikethrough,
                selected,
            };
            false
        }
        ffi::CellContentTag::BG_COLOR_PALETTE => {
            let bg = raw
                .bg_color_palette()
                .ok()
                .map(|idx| Color::from(palette[usize::from(idx.0)]));
            *out = CellData {
                bg,
                selected,
                ..CellData::default()
            };
            true
        }
        ffi::CellContentTag::BG_COLOR_RGB => {
            let bg = raw.bg_color_rgb().ok().map(Color::from);
            *out = CellData {
                bg,
                selected,
                ..CellData::default()
            };
            true
        }
        _ => {
            reset_cell(out);
            out.selected = selected;
            false
        }
    };
    if cacheable && col_x <= usize::from(u16::MAX) {
        raw_cache[slot] = (raw_u64, row_stamp, col_x as u16);
    }
}

struct RowMeta {
    blink: bool,
    has_sel: bool,
    row_hash: u64,
    bg_hash: u64,
    wrapped: bool,
    wrap_cont: bool,
    has_hyperlink: bool,
}

#[allow(clippy::too_many_arguments)]
fn rebuild_row(
    cell_it: &mut CellIterator<'static>,
    row: &RowIteration<'static, '_>,
    out: &mut Vec<CellData>,
    cols: u16,
    palette: &[RgbColor; 256],
    raw_cache: &mut [(u64, u16, u16); 128],
    row_stamp: u16,
    grapheme_scratch: &mut String,
) -> anyhow::Result<RowMeta> {
    let selection = row.selection()?;
    let (row_styled, wrapped, wrap_cont, has_hyperlink) = row
        .raw_row()
        .ok()
        .map(cell_ffi::row_multi)
        .unwrap_or((true, false, false, false));
    let width = cols as usize;
    let mut blink = false;
    let mut has_sel = false;
    let mut last_style: (u16, ResolvedStyle) = (0, ResolvedStyle::default());
    let mut style_cache: [(u16, ResolvedStyle); STYLE_CACHE_SLOTS] =
        [(0, ResolvedStyle::default()); STYLE_CACHE_SLOTS];
    let mut style_next = 0usize;
    let mut x = 0usize;
    let mut rh = 0x9e37_79b9_7f4a_7c15u64 ^ (width as u64);
    let mut bh = 0xc2b2_ae3d_27d4_eb4fu64 ^ (width as u64);
    let mut cells: CellIteration<'_, '_> = cell_it.update(row)?;
    while let Some(cell) = cells.next() {
        if x >= out.len() {
            out.push(CellData::default());
        }
        let col = x as u16;
        let selected = selection.is_some_and(|s| col >= s.start_x && col <= s.end_x);
        has_sel |= selected;
        let (head, tail) = out.split_at_mut(x);
        cell_data_into(
            cell,
            &mut tail[0],
            selected,
            row_styled,
            palette,
            raw_cache,
            row_stamp,
            x,
            head,
            &mut last_style,
            &mut style_cache,
            &mut style_next,
            grapheme_scratch,
        );
        blink |= tail[0].blink;
        if x < width {
            let (nr, nb) = hash_cell(rh, bh, &tail[0]);
            rh = nr;
            bh = nb;
        }
        x += 1;
    }
    if out.len() < width {
        out.resize_with(width, CellData::default);
    }
    out.truncate(width);
    for cell in out.iter_mut().skip(x) {
        reset_cell(cell);
        let (nr, nb) = hash_cell(rh, bh, cell);
        rh = nr;
        bh = nb;
    }
    Ok(RowMeta {
        blink,
        has_sel,
        row_hash: rh,
        bg_hash: bh,
        wrapped,
        wrap_cont,
        has_hyperlink,
    })
}

/// Iterate a snapshot into a plain `Frame`, updating `frame` IN PLACE.
pub(crate) fn snapshot_frame_into(
    terminal: &mut Terminal<'static, 'static>,
    render_state: &mut RenderState<'static>,
    row_it: &mut RowIterator<'static>,
    cell_it: &mut CellIterator<'static>,
    frame: &mut Frame,
    force_full: bool,
    pending: Option<(u32, u32)>,
) -> anyhow::Result<()> {
    let pending_wrap = terminal.is_cursor_pending_wrap()?;
    let autowrap = terminal.mode(libghostty_vt::terminal::Mode::WRAPAROUND)?;
    let snapshot: Snapshot = render_state.update(terminal)?;
    let cols = snapshot.cols()?;
    let rows = snapshot.rows()?;
    let colors = snapshot.colors()?;
    let cursor_viewport = snapshot.cursor_viewport()?;
    let cursor_visible = snapshot.cursor_visible()?;
    let cursor_color = snapshot.cursor_color()?.map(Color::from);

    let reshape =
        frame.cells.len() != rows as usize || frame.cells.iter().any(|r| r.len() != cols as usize);
    let full = force_full || reshape;
    let dirty = match (full, pending) {
        (true, _) => Dirty::Full,
        (false, Some(_)) => Dirty::Clean,
        (false, None) => snapshot.dirty()?,
    };
    let every_row = full || matches!(dirty, Dirty::Full);
    let some_rows = matches!(dirty, Dirty::Partial);

    let old_fg = frame.default_fg;
    let old_bg = frame.default_bg;
    frame.cols = cols;
    frame.rows = rows;
    frame.cursor = FrameCursor {
        x: cursor_viewport.map_or(0, |c| c.x),
        y: cursor_viewport.map_or(0, |c| c.y),
        visible: cursor_visible && cursor_viewport.is_some(),
        pending_wrap,
        autowrap,
    };
    frame.default_fg = colors.foreground.into();
    frame.default_bg = colors.background.into();
    frame.cursor_color = cursor_color;

    let rows_usize = rows as usize;
    if reshape {
        frame.cells.truncate(rows_usize);
        frame.cells.resize_with(rows_usize, || {
            RowCells::from_vec(vec![CellData::default(); cols as usize])
        });
        frame.row_gens.resize(rows_usize, 0);
        frame.row_has_selection.resize(rows_usize, false);
        frame.row_hashes.resize(rows_usize, 0);
        frame.bg_hashes.resize(rows_usize, 0);
        frame.row_wrapped.resize(rows_usize, false);
        frame.row_wrap_cont.resize(rows_usize, false);
        frame.row_has_hyperlink.resize(rows_usize, false);
    } else {
        if frame.row_has_selection.len() != rows_usize {
            frame.row_has_selection.resize(rows_usize, false);
        }
        if frame.row_hashes.len() != rows_usize {
            frame.row_hashes.resize(rows_usize, 0);
        }
        if frame.bg_hashes.len() != rows_usize {
            frame.bg_hashes.resize(rows_usize, 0);
        }
        if frame.row_wrapped.len() != rows_usize {
            frame.row_wrapped.resize(rows_usize, false);
        }
        if frame.row_wrap_cont.len() != rows_usize {
            frame.row_wrap_cont.resize(rows_usize, false);
        }
        if frame.row_has_hyperlink.len() != rows_usize {
            frame.row_has_hyperlink.resize(rows_usize, false);
        }
    }

    // Clean-frame fast path: skip all 60+ row_iterator_next / set_dirty FFI
    // calls when neither the engine nor a pending span dirtied any row.
    if !every_row && !some_rows && pending.is_none() {
        if frame.default_fg != old_fg || frame.default_bg != old_bg || frame.bg_hash == 0 {
            fold_frame_bg_hash(frame);
        }
        snapshot.set_dirty(Dirty::Clean)?;
        return Ok(());
    }

    let mut rebuilt = false;
    let mut rebuilt_blink = false;
    let mut y = 0usize;
    let mut grapheme_scratch = String::new();
    let mut raw_cache: [(u64, u16, u16); 128] = [(0, 0, 0); 128];
    let mut row_stamp: u16 = 0;
    let mut rows_iter: RowIteration<'_, '_> = row_it.update(&snapshot)?;
    while let Some(row) = rows_iter.next() {
        if y >= frame.cells.len() {
            break;
        }
        let row_dirty = every_row
            || (some_rows && row.dirty()?)
            || pending.is_some_and(|(a, b)| (y as u32) >= a && (y as u32) <= b);
        row.set_dirty(false)?;
        if row_dirty {
            row_stamp = row_stamp.wrapping_add(1);
            if row_stamp == 0 {
                raw_cache.fill((0, 0, 0));
                row_stamp = 1;
            }
            let row_cells = &mut frame.cells[y];
            if row_cells.len() != cols as usize {
                row_cells.resize_with(cols as usize, CellData::default);
            }
            let meta = rebuild_row(
                cell_it,
                row,
                row_cells,
                cols,
                &colors.palette,
                &mut raw_cache,
                row_stamp,
                &mut grapheme_scratch,
            )?;
            rebuilt_blink |= meta.blink;
            if let Some(s) = frame.row_has_selection.get_mut(y) {
                *s = meta.has_sel;
            }
            if let Some(h) = frame.row_hashes.get_mut(y) {
                *h = meta.row_hash;
            }
            if let Some(h) = frame.bg_hashes.get_mut(y) {
                *h = meta.bg_hash;
            }
            if let Some(w) = frame.row_wrapped.get_mut(y) {
                *w = meta.wrapped;
            }
            if let Some(wc) = frame.row_wrap_cont.get_mut(y) {
                *wc = meta.wrap_cont;
            }
            if let Some(hl) = frame.row_has_hyperlink.get_mut(y) {
                *hl = meta.has_hyperlink;
            }
            if let Some(g) = frame.row_gens.get_mut(y) {
                *g += 1;
            }
            rebuilt = true;
        }
        y += 1;
    }
    for (idx, (g, row)) in frame
        .row_gens
        .iter_mut()
        .zip(frame.cells.iter_mut())
        .enumerate()
        .skip(y)
    {
        for cell in row.iter_mut() {
            reset_cell(cell);
        }
        let (rh, bh) = hash_row(row);
        if let Some(s) = frame.row_has_selection.get_mut(idx) {
            *s = false;
        }
        if let Some(h) = frame.row_hashes.get_mut(idx) {
            *h = rh;
        }
        if let Some(h) = frame.bg_hashes.get_mut(idx) {
            *h = bh;
        }
        if let Some(w) = frame.row_wrapped.get_mut(idx) {
            *w = false;
        }
        if let Some(wc) = frame.row_wrap_cont.get_mut(idx) {
            *wc = false;
        }
        if let Some(hl) = frame.row_has_hyperlink.get_mut(idx) {
            *hl = false;
        }
        *g += 1;
    }
    fold_frame_bg_hash(frame);
    if every_row {
        frame.has_blink = rebuilt_blink;
    } else if rebuilt_blink {
        frame.has_blink = true;
    } else if rebuilt && frame.has_blink {
        frame.has_blink = frame.cells.iter().flatten().any(|c| c.blink);
    }
    snapshot.set_dirty(Dirty::Clean)?;
    Ok(())
}

/// Build a FRESH frame (one-shot callers, tests): full rebuild into a new
/// `Frame`.
pub fn snapshot_frame(
    terminal: &mut Terminal<'static, 'static>,
    render_state: &mut RenderState<'static>,
    row_it: &mut RowIterator<'static>,
    cell_it: &mut CellIterator<'static>,
) -> anyhow::Result<Frame> {
    let mut frame = Frame::default();
    snapshot_frame_into(
        terminal,
        render_state,
        row_it,
        cell_it,
        &mut frame,
        true,
        None,
    )?;
    Ok(frame)
}

#[cfg(test)]
#[path = "term/tests.rs"]
mod tests;
