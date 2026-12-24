//! Copy-on-write row storage for [`super::Frame`].
//!
//! `FrameRows` wraps `Arc<Vec<RowCells>>` and each `RowCells` wraps
//! `Arc<Vec<CellData>>`:
//! - `Frame::clone()` is O(1) (~50 ns vs ~64 µs deep copy of 12,000 cells).
//! - Unshared frames (`Arc::strong_count == 1`, the steady-state `sess.cache`)
//!   mutate rows and cells in place with zero heap allocations.
//! - Scrolled/previewed copies (`preedit::placement::preview`) clone only the
//!   outer row pointer table (~60 `Arc`s) without copying cell vectors.

use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use super::CellData;

/// Copy-on-write storage for a single terminal row's cells.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RowCells(Arc<Vec<CellData>>);

impl RowCells {
    #[inline]
    pub fn from_vec(v: Vec<CellData>) -> Self {
        Self(Arc::new(v))
    }
}

impl Deref for RowCells {
    type Target = Vec<CellData>;
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for RowCells {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.0)
    }
}

impl AsRef<[CellData]> for RowCells {
    #[inline]
    fn as_ref(&self) -> &[CellData] {
        self.0.as_slice()
    }
}

impl From<Vec<CellData>> for RowCells {
    #[inline]
    fn from(v: Vec<CellData>) -> Self {
        Self(Arc::new(v))
    }
}

impl FromIterator<CellData> for RowCells {
    #[inline]
    fn from_iter<T: IntoIterator<Item = CellData>>(iter: T) -> Self {
        Self(Arc::new(iter.into_iter().collect()))
    }
}

impl PartialEq<Vec<CellData>> for RowCells {
    fn eq(&self, other: &Vec<CellData>) -> bool {
        self.0.as_slice() == other.as_slice()
    }
}

impl<'a> IntoIterator for &'a RowCells {
    type Item = &'a CellData;
    type IntoIter = std::slice::Iter<'a, CellData>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a> IntoIterator for &'a mut RowCells {
    type Item = &'a mut CellData;
    type IntoIter = std::slice::IterMut<'a, CellData>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        Arc::make_mut(&mut self.0).iter_mut()
    }
}

/// Copy-on-write storage for a frame's 2D cell grid.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FrameRows(Arc<Vec<RowCells>>);

impl Deref for FrameRows {
    type Target = Vec<RowCells>;
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for FrameRows {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.0)
    }
}

impl AsRef<[RowCells]> for FrameRows {
    #[inline]
    fn as_ref(&self) -> &[RowCells] {
        self.0.as_slice()
    }
}

impl From<Vec<RowCells>> for FrameRows {
    #[inline]
    fn from(v: Vec<RowCells>) -> Self {
        Self(Arc::new(v))
    }
}

impl From<Vec<Vec<CellData>>> for FrameRows {
    fn from(rows: Vec<Vec<CellData>>) -> Self {
        Self(Arc::new(rows.into_iter().map(RowCells::from).collect()))
    }
}

impl PartialEq<Vec<Vec<CellData>>> for FrameRows {
    fn eq(&self, other: &Vec<Vec<CellData>>) -> bool {
        self.0.len() == other.len()
            && self
                .0
                .iter()
                .zip(other.iter())
                .all(|(a, b)| a.as_slice() == b.as_slice())
    }
}

impl<'a> IntoIterator for &'a FrameRows {
    type Item = &'a RowCells;
    type IntoIter = std::slice::Iter<'a, RowCells>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a> IntoIterator for &'a mut FrameRows {
    type Item = &'a mut RowCells;
    type IntoIter = std::slice::IterMut<'a, RowCells>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        Arc::make_mut(&mut self.0).iter_mut()
    }
}
