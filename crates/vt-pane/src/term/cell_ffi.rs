//! Batched FFI helpers over `libghostty_vt::ffi` (`ghostty_cell_get_multi`,
//! `ghostty_row_get_multi`) and direct palette resolution from `Style`.
//!
//! Keeps raw FFI pointer plumbing isolated in one small pure-function module.

use std::ffi::c_void;

use libghostty_vt::ffi;
use libghostty_vt::screen::{Cell, Row};
use libghostty_vt::style::{RgbColor, StyleColor};

use super::Color;

/// Extract the opaque `u64` backing a `Cell` for per-row direct-mapped lookup.
#[inline]
pub(crate) fn cell_as_u64(raw: Cell) -> u64 {
    const {
        assert!(std::mem::size_of::<Cell>() == std::mem::size_of::<ffi::Cell>());
        assert!(std::mem::align_of::<Cell>() == std::mem::align_of::<ffi::Cell>());
    }
    // SAFETY: `libghostty_vt::screen::Cell` is a single-field wrapper over
    // `ffi::Cell` (`u64`) with identical size and alignment (asserted above).
    unsafe { std::mem::transmute_copy(&raw) }
}

/// Batch-read `(content_tag, codepoint, wide, style_id)` from a raw cell in a
/// single C FFI call instead of 4–5 individual `ghostty_cell_get` calls.
#[inline]
pub(crate) fn cell_multi(raw: Cell) -> Option<(u32, u32, u32, u16)> {
    const KEYS: [ffi::CellData::Type; 4] = [
        ffi::CellData::CONTENT_TAG,
        ffi::CellData::CODEPOINT,
        ffi::CellData::WIDE,
        ffi::CellData::STYLE_ID,
    ];
    let raw_u64: ffi::Cell = cell_as_u64(raw);
    let mut tag: ffi::CellContentTag::Type = 0;
    let mut cp: u32 = 0;
    let mut wide: ffi::CellWide::Type = 0;
    let mut sid: ffi::StyleId = 0;
    let mut vals: [*mut c_void; 4] = [
        (&raw mut tag).cast(),
        (&raw mut cp).cast(),
        (&raw mut wide).cast(),
        (&raw mut sid).cast(),
    ];
    let mut written: usize = 0;
    // SAFETY: `KEYS` and `vals` have matching length 4 and documented C types.
    let rc = unsafe {
        ffi::ghostty_cell_get_multi(
            raw_u64,
            KEYS.len(),
            KEYS.as_ptr(),
            vals.as_mut_ptr(),
            &raw mut written,
        )
    };
    if rc == ffi::Result::SUCCESS && written == KEYS.len() {
        Some((tag, cp, wide, sid))
    } else {
        None
    }
}

/// Batch-read `(is_styled, is_wrapped, is_wrap_continuation, has_hyperlink)`
/// from a raw row in a single C FFI call.
#[inline]
pub(crate) fn row_multi(raw: Row) -> (bool, bool, bool, bool) {
    const {
        assert!(std::mem::size_of::<Row>() == std::mem::size_of::<ffi::Row>());
        assert!(std::mem::align_of::<Row>() == std::mem::align_of::<ffi::Row>());
    }
    const KEYS: [ffi::RowData::Type; 4] = [
        ffi::RowData::STYLED,
        ffi::RowData::WRAP,
        ffi::RowData::WRAP_CONTINUATION,
        ffi::RowData::HYPERLINK,
    ];
    // SAFETY: `libghostty_vt::screen::Row` is a single-field wrapper over
    // `ffi::Row` (`u64`) with identical size and alignment (asserted above).
    let raw_u64: ffi::Row = unsafe { std::mem::transmute_copy(&raw) };
    let mut styled = true;
    let mut wrapped = false;
    let mut wrap_cont = false;
    let mut hyperlink = false;
    let mut vals: [*mut c_void; 4] = [
        (&raw mut styled).cast(),
        (&raw mut wrapped).cast(),
        (&raw mut wrap_cont).cast(),
        (&raw mut hyperlink).cast(),
    ];
    let mut written: usize = 0;
    // SAFETY: `KEYS` and `vals` have matching length 4 and documented C types.
    let rc = unsafe {
        ffi::ghostty_row_get_multi(
            raw_u64,
            KEYS.len(),
            KEYS.as_ptr(),
            vals.as_mut_ptr(),
            &raw mut written,
        )
    };
    if rc == ffi::Result::SUCCESS && written == KEYS.len() {
        (styled, wrapped, wrap_cont, hyperlink)
    } else {
        (
            raw.is_styled().unwrap_or(true),
            raw.is_wrapped().unwrap_or(false),
            raw.is_wrap_continuation().unwrap_or(false),
            raw.has_hyperlink().unwrap_or(false),
        )
    }
}

/// Resolve a `StyleColor` against the snapshot's 256-color palette without
/// extra `fg_color()` / `bg_color()` FFI calls.
#[inline]
pub(crate) fn resolve_style_color(sc: StyleColor, palette: &[RgbColor; 256]) -> Option<Color> {
    match sc {
        StyleColor::None => None,
        StyleColor::Palette(idx) => Some(Color::from(palette[usize::from(idx.0)])),
        StyleColor::Rgb(rgb) => Some(Color::from(rgb)),
    }
}
