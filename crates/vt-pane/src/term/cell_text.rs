//! Compact inline UTF-8 storage for a single terminal cell's grapheme cluster.
//!
//! 99.999% of terminal cells hold either empty text, a 1-byte ASCII char, a
//! 3-byte CJK ideograph, or a 4-7 byte emoji sequence. Storing up to 14 bytes
//! inline inside a 16-byte enum (`size_of::<CellText>() == 16`) eliminates
//! ~12,000 per-cell heap allocations on a 200x60 terminal frame and makes
//! `Frame::clone()` a pure contiguous copy.

use std::fmt;
use std::ops::Deref;

const INLINE_CAP: usize = 14;

#[derive(Clone)]
enum Repr {
    Inline {
        len: u8,
        buf: [u8; INLINE_CAP],
    },
    // Thin 8-byte pointer keeps `size_of::<CellText>() == 16` (vs 24 for raw String/Box<str>).
    #[allow(clippy::box_collection)]
    Heap(Box<String>),
}

/// Grapheme cluster text stored inline up to 14 UTF-8 bytes, spilling to heap
/// only for extraordinarily long multi-codepoint clusters.
#[derive(Clone)]
pub struct CellText(Repr);

impl CellText {
    pub const EMPTY: Self = Self(Repr::Inline {
        len: 0,
        buf: [0; INLINE_CAP],
    });

    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            Repr::Inline { len, buf } => {
                // SAFETY: every write path populates `buf[..*len]` with valid UTF-8.
                unsafe { std::str::from_utf8_unchecked(&buf[..usize::from(*len)]) }
            }
            Repr::Heap(s) => s.as_str(),
        }
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        self.as_str().as_bytes()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        match &self.0 {
            Repr::Inline { len, .. } => *len == 0,
            Repr::Heap(s) => s.is_empty(),
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.0 = Repr::Inline {
            len: 0,
            buf: [0; INLINE_CAP],
        };
    }

    #[inline]
    pub fn from_char(ch: char) -> Self {
        let mut buf = [0u8; INLINE_CAP];
        let len = if ch.is_ascii() {
            buf[0] = ch as u8;
            1u8
        } else {
            ch.encode_utf8(&mut buf).len() as u8
        };
        Self(Repr::Inline { len, buf })
    }

    #[inline]
    pub fn set_char(&mut self, ch: char) {
        *self = Self::from_char(ch);
    }

    /// Mix UTF-8 content into an FxHash accumulator in 2 word-wide steps for
    /// the common inline representation (avoiding per-byte loops).
    #[inline]
    pub(crate) fn hash_into(&self, mut h: u64, fx_k: u64) -> u64 {
        match &self.0 {
            Repr::Inline { len, buf } => {
                if *len == 0 {
                    return h;
                }
                let w0 = u64::from_le_bytes([
                    buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
                ]);
                h = (h.rotate_left(5) ^ w0).wrapping_mul(fx_k);
                let w1 = u64::from_le_bytes([
                    buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], *len, 0,
                ]);
                (h.rotate_left(5) ^ w1).wrapping_mul(fx_k)
            }
            Repr::Heap(s) => {
                let bytes = s.as_bytes();
                let mut chunks = bytes.chunks_exact(8);
                for chunk in &mut chunks {
                    let w = u64::from_le_bytes([
                        chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6],
                        chunk[7],
                    ]);
                    h = (h.rotate_left(5) ^ w).wrapping_mul(fx_k);
                }
                let rem = chunks.remainder();
                let mut tail = [0u8; 8];
                tail[..rem.len()].copy_from_slice(rem);
                let w = u64::from_le_bytes(tail) ^ ((bytes.len() as u64) << 56);
                (h.rotate_left(5) ^ w).wrapping_mul(fx_k)
            }
        }
    }

    #[inline]
    pub fn set_str(&mut self, s: &str) {
        let bytes = s.as_bytes();
        if bytes.len() <= INLINE_CAP {
            let mut buf = [0u8; INLINE_CAP];
            buf[..bytes.len()].copy_from_slice(bytes);
            self.0 = Repr::Inline {
                len: bytes.len() as u8,
                buf,
            };
        } else if let Repr::Heap(existing) = &mut self.0 {
            existing.clear();
            existing.push_str(s);
        } else {
            self.0 = Repr::Heap(Box::new(s.to_owned()));
        }
    }
}

impl Default for CellText {
    #[inline]
    fn default() -> Self {
        Self::EMPTY
    }
}

impl Deref for CellText {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for CellText {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl From<&str> for CellText {
    #[inline]
    fn from(s: &str) -> Self {
        let mut t = Self::EMPTY;
        t.set_str(s);
        t
    }
}

impl From<String> for CellText {
    #[inline]
    fn from(s: String) -> Self {
        if s.len() <= INLINE_CAP {
            Self::from(s.as_str())
        } else {
            Self(Repr::Heap(Box::new(s)))
        }
    }
}

impl From<char> for CellText {
    #[inline]
    fn from(ch: char) -> Self {
        let mut t = Self::EMPTY;
        t.set_char(ch);
        t
    }
}

impl PartialEq for CellText {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for CellText {}

impl PartialEq<str> for CellText {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for CellText {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for CellText {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

impl fmt::Debug for CellText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for CellText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.as_str(), f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_text_is_compact_and_roundtrips_inline_and_heap() {
        assert_eq!(std::mem::size_of::<CellText>(), 16);
        let mut t = CellText::EMPTY;
        assert!(t.is_empty());
        t.set_char('A');
        assert_eq!(t, "A");
        t.set_char('\u{6C49}');
        assert_eq!(t, "\u{6C49}");
        let long = "a\u{0301}".repeat(10);
        t.set_str(&long);
        assert_eq!(t.as_str(), long);
        t.clear();
        assert!(t.is_empty());
    }
}
