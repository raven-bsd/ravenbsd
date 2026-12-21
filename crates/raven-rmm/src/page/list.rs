// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! A bounded inline list of physical page numbers.
//!
//! A short capture owns one or a few frames. Keeping their page numbers in a fixed inline array
//! avoids allocating vectors for owned frames and pinned client frames on small RPCs.
//! A capture larger than [`INLINE_PAGES`] spills
//! once into a heap vector with the exact capacity; the inline array stays the common path.
//!
//! This mirrors the FreeBSD/DragonFly small-array ownership shape, not a new allocator: the
//! physical frame allocator and the capture-slot ownership are unchanged.

use alloc::vec::Vec;

use crate::PhysAddr;

/// Page numbers kept inline without a heap allocation.
pub const INLINE_PAGES: usize = 8;

/// A list of physical page numbers with bounded inline storage.
pub struct PageList {
    inline: [PhysAddr; INLINE_PAGES],
    len: usize,
    spill: Option<Vec<PhysAddr>>,
}

impl PageList {
    /// An empty list with inline storage.
    pub const fn new() -> Self {
        Self {
            inline: [PhysAddr(0); INLINE_PAGES],
            len: 0,
            spill: None,
        }
    }

    /// An empty list that will receive `pages` entries.
    ///
    /// A list that cannot fit inline reserves its heap vector now, so the pushes that follow do
    /// not reallocate. A short list reserves nothing.
    pub fn with_capacity(pages: usize) -> Self {
        Self::try_with_capacity(pages).expect("page list capacity")
    }

    /// Reserve capture storage before pinning any client pages.
    pub fn try_with_capacity(pages: usize) -> Result<Self, alloc::collections::TryReserveError> {
        let mut list = Self::new();
        if pages > INLINE_PAGES {
            let mut spill = Vec::new();
            spill.try_reserve_exact(pages)?;
            list.spill = Some(spill);
        }
        Ok(list)
    }

    /// Append one page number.
    pub fn push(&mut self, page: PhysAddr) {
        if self.spill.is_none() {
            if let Some(slot) = self.inline.get_mut(self.len) {
                *slot = page;
                self.len = self.len.saturating_add(1);
                return;
            }
            let mut spill = Vec::with_capacity(INLINE_PAGES.saturating_mul(2));
            spill.extend_from_slice(&self.inline);
            self.spill = Some(spill);
        }
        if let Some(spill) = self.spill.as_mut() {
            spill.push(page);
        }
    }

    /// Number of page numbers in the list.
    pub fn len(&self) -> usize {
        match self.spill.as_ref() {
            Some(spill) => spill.len(),
            None => self.len,
        }
    }

    /// True when the list holds no page number.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The page number at `index`.
    pub fn get(&self, index: usize) -> Option<PhysAddr> {
        match self.spill.as_ref() {
            Some(spill) => spill.get(index).copied(),
            None => self.inline.get(index).copied().filter(|_| index < self.len),
        }
    }

    /// The page numbers as a contiguous slice.
    pub fn as_slice(&self) -> &[PhysAddr] {
        match self.spill.as_ref() {
            Some(spill) => spill.as_slice(),
            None => self.inline.get(..self.len).unwrap_or(&[]),
        }
    }

    /// Mutable view of the initialized prefix, including any repeated frame
    /// identities. Allows teardown to reuse this storage as a release list.
    pub fn as_mut_slice(&mut self) -> &mut [PhysAddr] {
        match self.spill.as_mut() {
            Some(spill) => spill.as_mut_slice(),
            None => self.inline.get_mut(..self.len).unwrap_or(&mut []),
        }
    }

    /// True when the list owns a heap vector.
    ///
    /// This is the per-buffer heap-metadata signal: a short capture reports `false` for every
    /// one of its page lists.
    pub fn spilled(&self) -> bool {
        self.spill.is_some()
    }

    /// Drop every page number without freeing the pages themselves.
    pub fn clear(&mut self) {
        self.len = 0;
        self.spill = None;
    }
}

impl Default for PageList {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "list_ut.rs"]
mod tests;
