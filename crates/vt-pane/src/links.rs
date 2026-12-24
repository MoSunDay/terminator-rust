//! Resolve explicit OSC 8 links or visible HTTP(S) text at a viewport cell.
//!
//! Uses libghostty's compiled plain-text `Formatter` over the wrapped row span
//! (eliminating per-cell `grid_ref` FFI storms and natively skipping wide
//! spacer cells / handling arbitrary grapheme clusters) plus an O(L) single-pass
//! parenthesis balancer.

use std::cell::RefCell;

use libghostty_vt::{
    fmt::{Format, Formatter, FormatterOptions},
    screen::CellWide,
    selection::Selection,
    terminal::{Point, PointCoordinate},
    Terminal,
};

use crate::term::Frame;
use crate::Session;

const MAX_URL: usize = 8192;
const MAX_LINE_BYTES: usize = MAX_URL * 2;

thread_local! {
    static LINK_LINE_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static LINK_SUFFIX_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static LINK_FRAME_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[inline]
fn is_url_delim_ascii(b: u8) -> bool {
    b <= 0x20 || b == 0x7f || matches!(b, b'<' | b'>' | b'"' | b'\'' | b'`' | b'[' | b']')
}

#[inline]
fn is_cell_delim(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return true;
    }
    if bytes.len() == 1 {
        return is_url_delim_ascii(bytes[0]);
    }
    text.chars().any(|c| {
        c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | '\'' | '`' | '[' | ']')
    })
}

fn web_url(text: &str) -> Option<String> {
    let rest = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))?;
    if rest.is_empty() || text.len() > MAX_URL {
        return None;
    }
    if text.is_ascii() {
        if text.bytes().any(|b| b <= 0x20 || b == 0x7f) {
            return None;
        }
    } else if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(text.to_owned())
}

fn point(x: u16, y: u32) -> Point {
    Point::Viewport(PointCoordinate { x, y })
}

/// Format `[start..=end]` as plain text into a reusable heap buffer, falling
/// back to `format_alloc` only when multi-byte UTF-8 exceeds `MAX_LINE_BYTES`.
fn format_range_into(
    term: &Terminal<'_, '_>,
    start: Point,
    end: Point,
    buf: &mut Vec<u8>,
) -> Option<usize> {
    let sref = term.grid_ref(start).ok()?;
    let eref = term.grid_ref(end).ok()?;
    let sel = Selection::new(sref, eref, false);
    let opts = FormatterOptions::new()
        .with_format(Format::Plain)
        .with_unwrap(true)
        .with_trim(false)
        .with_selection(&sel);
    let mut fmt = Formatter::new(term, opts).ok()?;
    if buf.len() < MAX_LINE_BYTES {
        buf.resize(MAX_LINE_BYTES, 0);
    }
    match fmt.format_buf(buf) {
        Ok(n) => Some(n),
        Err(libghostty_vt::Error::OutOfSpace { .. }) => {
            let owned = fmt.format_alloc(None).ok()?;
            let slice = owned.as_ref();
            buf.clear();
            buf.extend_from_slice(slice);
            Some(buf.len())
        }
        Err(_) => None,
    }
}

/// Zero-FFI hyperlink resolution over a cached [`Frame`], falling back to
/// `term.grid_ref` ONLY when the clicked row carries an OSC 8 hyperlink flag.
pub fn at_frame(term: &Terminal<'_, '_>, frame: &Frame, mut x: u16, y: u32) -> Option<String> {
    let cols = usize::from(frame.cols);
    let rows = frame.cells.len();
    let yi = y as usize;
    if cols == 0 || usize::from(x) >= cols || yi >= rows {
        return None;
    }
    if frame.row_wrapped.len() != rows || frame.row_wrap_cont.len() != rows {
        return at(term, x, y);
    }
    let row = &frame.cells[yi];
    if row.len() < cols {
        return at(term, x, y);
    }
    // Clicking the trailing spacer of a wide character resolves to its head cell.
    if x > 0 && row[usize::from(x)].text.is_empty() && row[usize::from(x - 1)].wide {
        x -= 1;
    }
    if frame.row_has_hyperlink.get(yi).copied().unwrap_or(false) {
        if let Ok(gref) = term.grid_ref(point(x, y)) {
            if gref
                .cell()
                .ok()
                .and_then(|c| c.has_hyperlink().ok())
                .unwrap_or(false)
            {
                let mut uri = [0u8; MAX_URL];
                if let Ok(n) = gref.hyperlink_uri(&mut uri) {
                    if n > 0 {
                        return web_url(std::str::from_utf8(&uri[..n]).ok()?);
                    }
                }
            }
        }
    }
    if is_cell_delim(row[usize::from(x)].text.as_str()) {
        return None;
    }

    let mut first = yi;
    while first > 0 && (yi - first) * cols < MAX_URL && frame.row_wrap_cont[first] {
        first -= 1;
    }
    let mut last = yi;
    while last + 1 < rows && (last - first + 1) * cols <= MAX_LINE_BYTES && frame.row_wrapped[last]
    {
        last += 1;
    }

    // Walk backward from `(x, yi)` to the start of the delimited token
    // containing the clicked cell, skipping soft-wrap `SpacerHead` padding and
    // wide-glyph trailing spacers.
    let mut sy = yi;
    let mut sx = usize::from(x);
    loop {
        let (py, px) = if sx > 0 {
            (sy, sx - 1)
        } else if sy > first {
            (sy - 1, cols - 1)
        } else {
            break;
        };
        let pcells = &frame.cells[py];
        if px >= pcells.len() {
            break;
        }
        let pc = &pcells[px];
        if pc.text.is_empty() {
            // Wide spacer tail (preceded by wide head) or soft-wrap SpacerHead.
            if (px > 0 && pcells[px - 1].wide) || (px + 1 == cols && frame.row_wrapped[py]) {
                sy = py;
                sx = px;
                continue;
            }
            break;
        }
        if is_cell_delim(pc.text.as_str()) {
            break;
        }
        sy = py;
        sx = px;
    }

    LINK_FRAME_BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        buf.clear();
        buf.reserve(((last - sy + 1) * cols).min(MAX_LINE_BYTES));
        let mut clicked = 0usize;
        let mut open_parens = 0usize;
        let mut close_parens = 0usize;
        let mut all_ascii = true;
        let mut ry = sy;
        let mut cx = sx;
        'scan: while ry <= last {
            let cells = &frame.cells[ry];
            let row_end = cols.min(cells.len());
            while cx < row_end {
                if ry == yi && cx == usize::from(x) {
                    clicked = buf.len();
                }
                let c = &cells[cx];
                let bytes = c.text.as_bytes();
                if bytes.len() == 1 {
                    let b = bytes[0];
                    if is_url_delim_ascii(b) {
                        break 'scan;
                    }
                    open_parens += usize::from(b == b'(');
                    close_parens += usize::from(b == b')');
                    buf.push(b);
                    cx += 1;
                } else if bytes.is_empty() {
                    if cx + 1 == cols && frame.row_wrapped[ry] {
                        cx += 1;
                        continue;
                    }
                    break 'scan;
                } else {
                    if is_cell_delim(c.text.as_str()) {
                        break 'scan;
                    }
                    all_ascii = false;
                    buf.extend_from_slice(bytes);
                    cx += if c.wide { 2 } else { 1 };
                }
            }
            if buf.len() > MAX_LINE_BYTES {
                return None;
            }
            ry += 1;
            cx = 0;
        }

        // SAFETY: only valid UTF-8 `CellText` slices and ASCII bytes were pushed.
        let token = unsafe { std::str::from_utf8_unchecked(&buf) };
        // Fast path: token starts directly with http(s):// (covers >99% of clicks).
        if token.starts_with("https://") || token.starts_with("http://") {
            let mut end = token.len();
            loop {
                let before = end;
                while end > 0 && matches!(buf[end - 1], b'.' | b',' | b';' | b'!' | b':') {
                    end -= 1;
                }
                while end > 0 && buf[end - 1] == b')' && close_parens > open_parens {
                    end -= 1;
                    close_parens -= 1;
                }
                if end == before {
                    break;
                }
            }
            if clicked >= end {
                return None;
            }
            let cand = &token[..end];
            if cand.len() > MAX_URL {
                return None;
            }
            let rest = cand
                .strip_prefix("https://")
                .or_else(|| cand.strip_prefix("http://"))?;
            if rest.is_empty() {
                return None;
            }
            if !all_ascii && cand.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return None;
            }
            return Some(cand.to_owned());
        }
        // Fallback for tokens with leading wrappers like `(https://example.com/foo)`.
        text_at(token, clicked)
    })
}

/// Resolve an explicit OSC 8 or plain HTTP(S) link on `sess` using the cached
/// frame (zero FFI on plain URLs).
pub fn at_session(sess: &mut Session, x: u16, y: u32) -> Option<String> {
    let _ = crate::task::frame_cached(sess);
    at_frame(&sess.term, &sess.cache, x, y)
}

/// Hyperlink resolution only runs for a deliberate modifier-click, never PTY output.
pub fn at(term: &Terminal<'_, '_>, mut x: u16, y: u32) -> Option<String> {
    let cols = term.cols().ok()?;
    let rows = u32::from(term.rows().ok()?);
    if cols == 0 || x >= cols || y >= rows {
        return None;
    }
    let mut gref = term.grid_ref(point(x, y)).ok()?;
    let mut raw = gref.cell().ok()?;
    // Clicking the trailing spacer of a wide character resolves to its head cell.
    if raw.wide().ok() == Some(CellWide::SpacerTail) && x > 0 {
        x -= 1;
        gref = term.grid_ref(point(x, y)).ok()?;
        raw = gref.cell().ok()?;
    }
    if raw.has_hyperlink().unwrap_or(false) {
        let mut uri = [0u8; MAX_URL];
        if let Ok(n) = gref.hyperlink_uri(&mut uri) {
            if n > 0 {
                return web_url(std::str::from_utf8(&uri[..n]).ok()?);
            }
        }
    }
    // Plain web URLs contain no whitespace: an empty cell can never be inside one.
    if !raw.has_text().unwrap_or(false) {
        return None;
    }

    let mut first = y;
    while first > 0 && (y - first) * u32::from(cols) < MAX_URL as u32 {
        if !term
            .grid_ref(point(0, first))
            .ok()?
            .row()
            .ok()?
            .is_wrap_continuation()
            .ok()?
        {
            break;
        }
        first -= 1;
    }
    let mut last = y;
    while last + 1 < rows && (last - first + 1) * u32::from(cols) <= MAX_LINE_BYTES as u32 {
        if !term
            .grid_ref(point(0, last))
            .ok()?
            .row()
            .ok()?
            .is_wrapped()
            .ok()?
        {
            break;
        }
        last += 1;
    }

    LINK_LINE_BUF.with(|line_cell| {
        let mut line_buf = line_cell.borrow_mut();
        let line_len =
            format_range_into(term, point(0, first), point(cols - 1, last), &mut line_buf)?;
        let line = std::str::from_utf8(&line_buf[..line_len]).ok()?;

        // ASCII wrapped lines map 1:1 from cell index to byte offset (no wide
        // spacers or multi-byte UTF-8), avoiding a second Formatter pass.
        // For non-ASCII lines, format the SUFFIX from `(x, y)` to the same end
        // point so `line.len() - suffix.len()` gives the exact byte offset of
        // `(x, y)` even when leading cells `0..x` are empty.
        let clicked = if x == 0 && y == first {
            0
        } else if line.is_ascii() {
            (y - first) as usize * usize::from(cols) + usize::from(x)
        } else {
            LINK_SUFFIX_BUF.with(|suf_cell| {
                let mut suffix_buf = suf_cell.borrow_mut();
                format_range_into(term, point(x, y), point(cols - 1, last), &mut suffix_buf)
                    .map(|suffix_len| line.len().saturating_sub(suffix_len))
            })?
        };

        text_at(line, clicked)
    })
}

fn text_at(line: &str, clicked: usize) -> Option<String> {
    for (start, _) in line.match_indices("http") {
        let rest = &line[start..];
        if !(rest.starts_with("https://") || rest.starts_with("http://")) {
            continue;
        }
        let end = rest
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '`' | '[' | ']')
            })
            .unwrap_or(rest.len());
        let mut candidate = &rest[..end];
        // Alternately trim trailing sentence punctuation and excess unbalanced
        // `)` in O(L) total time so `(https://example.com/foo.)` and
        // `(https://example.com/foo):` both resolve cleanly without rescanning.
        let mut open = 0usize;
        let mut close = 0usize;
        for b in candidate.bytes() {
            if b == b'(' {
                open += 1;
            } else if b == b')' {
                close += 1;
            }
        }
        loop {
            let before = candidate.len();
            candidate = candidate.trim_end_matches(['.', ',', ';', '!', ':']);
            while candidate.ends_with(')') && close > open {
                candidate = &candidate[..candidate.len() - 1];
                close -= 1;
            }
            if candidate.len() == before {
                break;
            }
        }
        if clicked >= start && clicked < start + candidate.len() {
            return web_url(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_query_and_hyphenated_code() {
        let s = "Opened https://accounts.feishu.cn/oauth/v1/device/verify?flow_id=abc&user_code=PAFP-N8YK in your browser.";
        assert_eq!(
            text_at(s, 30).as_deref(),
            Some(
                "https://accounts.feishu.cn/oauth/v1/device/verify?flow_id=abc&user_code=PAFP-N8YK"
            )
        );
        assert!(text_at(s, 0).is_none());
    }

    #[test]
    fn osc8_label_resolves_actual_target_and_blocks_other_schemes() {
        let mut term = Terminal::new(40, 4).unwrap();
        term.vt_write(b"\x1b]8;;https://example.com/?a=1&b=2\x1b\\label\x1b]8;;\x1b\\");
        assert_eq!(
            at(&term, 2, 0).as_deref(),
            Some("https://example.com/?a=1&b=2")
        );
        term.vt_write(b"\r\x1b]8;;file:///tmp/example\x1b\\label\x1b]8;;\x1b\\");
        assert!(at(&term, 2, 0).is_none());
    }

    #[test]
    fn plain_link_across_terminal_wrap() {
        let mut term = Terminal::new(20, 6).unwrap();
        term.vt_write(b"URL https://example.com/verify?flow_id=abc&user_code=PAFP-N8YK end");
        assert_eq!(
            at(&term, 8, 1).as_deref(),
            Some("https://example.com/verify?flow_id=abc&user_code=PAFP-N8YK")
        );
    }

    #[test]
    fn wide_cjk_characters_in_url_stay_intact() {
        let mut term = Terminal::new(60, 4).unwrap();
        term.vt_write("see https://en.wikipedia.org/wiki/\u{4E2D}\u{6587}/page ok".as_bytes());
        // Click on the wide char head, its spacer tail, and the suffix after it.
        let want = Some("https://en.wikipedia.org/wiki/\u{4E2D}\u{6587}/page");
        // "see https://en.wikipedia.org/wiki/" is 34 ASCII cols -> 中 is at cols 34..36.
        assert_eq!(at(&term, 34, 0).as_deref(), want);
        assert_eq!(at(&term, 35, 0).as_deref(), want);
        assert_eq!(at(&term, 40, 0).as_deref(), want);
        // Empty cell past end returns None.
        assert_eq!(at(&term, 55, 0), None);
    }

    #[test]
    fn non_ascii_url_with_empty_leading_cells_and_paren_punct() {
        let mut term = Terminal::new(60, 4).unwrap();
        // Cursor jumps to col 10 (1-based) leaving cells 0..9 empty before a non-ASCII URL.
        term.vt_write("\x1b[1;10Hhttps://example.com/\u{4E2D}\u{6587}".as_bytes());
        assert_eq!(
            at(&term, 9, 0).as_deref(),
            Some("https://example.com/\u{4E2D}\u{6587}")
        );
        assert_eq!(
            text_at("(https://example.com/foo.)", 5).as_deref(),
            Some("https://example.com/foo")
        );
        assert_eq!(
            text_at("(https://example.com/foo):", 5).as_deref(),
            Some("https://example.com/foo")
        );
        // Many unbalanced trailing `).` pairs trim in linear time.
        let nested = format!("https://example.com/a{}", ").".repeat(2000));
        assert_eq!(
            text_at(&nested, 5).as_deref(),
            Some("https://example.com/a")
        );
    }

    #[test]
    fn at_frame_matches_at_for_wrapped_cjk_and_osc8() {
        let mut term = Terminal::new(24, 6).unwrap();
        term.vt_write(
            "go https://example.com/\u{4E2D}\u{6587}/wrapped_segment_here ok\r\n\x1b]8;;https://osc8.test/a\x1b\\click\x1b]8;;\x1b\\"
                .as_bytes(),
        );
        let mut rs = libghostty_vt::render::RenderState::new().unwrap();
        let mut ri = libghostty_vt::render::RowIterator::new().unwrap();
        let mut ci = libghostty_vt::render::CellIterator::new().unwrap();
        let frame = crate::term::snapshot_frame(&mut term, &mut rs, &mut ri, &mut ci).unwrap();
        assert_eq!(at_frame(&term, &frame, 10, 0), at(&term, 10, 0));
        assert_eq!(at_frame(&term, &frame, 5, 1), at(&term, 5, 1));
        assert_eq!(at_frame(&term, &frame, 2, 3), at(&term, 2, 3));
        assert_eq!(
            at_frame(&term, &frame, 2, 3).as_deref(),
            Some("https://osc8.test/a")
        );
    }
}
