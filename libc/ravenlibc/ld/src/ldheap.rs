// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The loader's page-mapped allocation policy.
//!
//! The loader's ELF views live for the process lifetime, so the heap never returns individual
//! allocations to the kernel. It maps page-aligned anonymous chunks on demand, grows regular
//! chunk sizes geometrically and gives large requests a chunk sized for that request.

use core::alloc::Layout;

/// The kernel page size.
pub const PAGE: usize = 4096;
/// The first chunk mapped by an empty heap.
pub const INITIAL_CHUNK: usize = 16 * 1024;
/// The largest chunk the regular growth schedule maps.
pub const MAX_REGULAR_CHUNK: usize = 64 * 1024;
/// The minimum alignment the heap hands out.
const MIN_ALIGN: usize = 16;

/// The bump state behind the target global allocator.
pub struct LdHeap {
    base: usize,
    used: usize,
    capacity: usize,
    next_chunk: usize,
    mapped_bytes: usize,
    chunks: usize,
    map_calls: usize,
}

impl LdHeap {
    /// An empty heap.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            base: 0,
            used: 0,
            capacity: 0,
            next_chunk: INITIAL_CHUNK,
            mapped_bytes: 0,
            chunks: 0,
            map_calls: 0,
        }
    }

    /// Allocate `layout` from the current chunk, mapping a new chunk through `map` when needed.
    ///
    /// `map` is called with a page-multiple length and must return a page-aligned base address
    /// or `None` when the mapping failed. Old chunks are never unmapped.
    pub fn alloc(
        &mut self,
        layout: Layout,
        map: impl FnOnce(usize) -> Option<usize>,
    ) -> Option<usize> {
        let align = layout.align().max(MIN_ALIGN);
        let size = layout.size().max(1);
        if let Some(start) = round_up(self.used, align)
            && let Some(end) = start.checked_add(size)
            && end <= self.capacity
            && let Some(address) = self.base.checked_add(start)
        {
            self.used = end;
            return Some(address);
        }
        let needed = aligned_chunk_len(size, align)?;
        let len = self.next_chunk.max(needed);
        self.map_calls = self.map_calls.saturating_add(1);
        let raw = map(len)?;
        self.chunks = self.chunks.saturating_add(1);
        self.mapped_bytes = self.mapped_bytes.saturating_add(len);
        let start = round_up(raw, align)?;
        let offset = start.checked_sub(raw)?;
        let end = offset.checked_add(size)?;
        if end > len {
            return None;
        }
        if needed <= self.next_chunk {
            self.next_chunk = self
                .next_chunk
                .checked_mul(2)
                .unwrap_or(MAX_REGULAR_CHUNK)
                .min(MAX_REGULAR_CHUNK);
        }
        self.base = start;
        self.used = size;
        self.capacity = len.checked_sub(offset)?;
        Some(start)
    }

    /// Total bytes mapped across all chunks.
    #[must_use]
    pub const fn mapped_bytes(&self) -> usize {
        self.mapped_bytes
    }

    /// How many chunks were mapped successfully.
    #[must_use]
    pub const fn chunk_count(&self) -> usize {
        self.chunks
    }

    /// How many times the backing map operation was called.
    #[must_use]
    pub const fn map_calls(&self) -> usize {
        self.map_calls
    }
}

impl Default for LdHeap {
    fn default() -> Self {
        Self::new()
    }
}

fn round_up(value: usize, align: usize) -> Option<usize> {
    if align <= 1 {
        return Some(value);
    }
    value
        .checked_add(align.checked_sub(1)?)
        .map(|value| value & !(align - 1))
}

/// The chunk length needed to place `size` bytes at an `align`-aligned address.
///
/// A mapped chunk starts on a page boundary, so alignments up to a page need no slack. For a
/// larger power-of-two alignment the worst page-aligned base sits one page past a boundary,
/// leaving `align - PAGE` bytes of maximum padding.
fn aligned_chunk_len(size: usize, align: usize) -> Option<usize> {
    let slack = if align > PAGE {
        align.checked_sub(PAGE)?
    } else {
        0
    };
    round_up(size.checked_add(slack)?, PAGE)
}

#[cfg(test)]
#[path = "ldheap_ut.rs"]
mod tests;
