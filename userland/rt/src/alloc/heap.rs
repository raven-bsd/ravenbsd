// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Policy A mixed-size heap: bitmap-indexed bins, boundary tags, immediate
//! coalescing, explicit mapping ownership, in-place realloc and dedicated
//! large-allocation support.

use core::alloc::Layout;
use core::ptr;

#[cfg(test)]
use alloc_crate::vec::Vec;

use super::PageSource;
use super::bins::{BIN_COUNT, Bins, bin_index};
use super::block::{
    BlockHeader, aligned_block_offset, block_from_payload, next_block, payload_ptr, prev_block,
    read_header, read_links, same_extent, write_header,
};
use super::extent::{EmptyList, UnmapOutcome, init_extent, release_mapping};
#[cfg(test)]
use super::layout::MIN_BLOCK;
use super::layout::{
    EMPTY_RETENTION_BUDGET, INITIAL_EXTENT, LARGE, MAX_ADAPTIVE_EXTENT, MIN_BLOCK_UNITS, PAGE_SIZE,
    bytes_to_units, dedicated_len, effective_align, minimum_extent_len, mixed_block_units,
    round_up, units_to_bytes, validate_extent_len,
};

/// Number of LIFO nodes inspected per bin on the bounded common path.
const FAST_PROBES: usize = 3;

/// Result of the locked first phase of `GlobalAlloc::realloc`.
///
/// `Move` means the replacement was allocated under the lock while the old
/// allocation remains live and owned by the caller. The caller copies outside
/// the metadata lock and then frees the old allocation with its original
/// layout; `Failed` leaves the old allocation untouched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReallocStart {
    InPlace(*mut u8),
    Move(*mut u8),
    Failed,
}

pub(crate) struct Heap {
    bins: Bins,
    empty: EmptyList,
    spare: *mut u8,
    mixed_extents: usize,
    mixed_bytes: usize,
    release_failures: usize,
    release_uncertain: usize,
}

impl Heap {
    pub(crate) const fn new() -> Self {
        Self {
            bins: Bins::new(),
            empty: EmptyList::new(),
            spare: ptr::null_mut(),
            mixed_extents: 0,
            mixed_bytes: 0,
            release_failures: 0,
            release_uncertain: 0,
        }
    }

    pub(crate) fn alloc(&mut self, source: &mut dyn PageSource, layout: Layout) -> *mut u8 {
        if dedicated_len(layout).is_some() {
            self.alloc_dedicated(source, layout)
        } else {
            self.alloc_mixed(source, layout)
        }
    }

    pub(crate) fn dealloc(
        &mut self,
        source: &mut dyn PageSource,
        pointer: *mut u8,
        layout: Layout,
    ) {
        if pointer.is_null() {
            return;
        }
        if let Some(len) = dedicated_len(layout) {
            self.free_dedicated(source, pointer, len);
            return;
        }
        // SAFETY: the caller returns a live mixed-heap payload pointer with the
        // same layout used for allocation, so its block header is valid.
        let block = unsafe { block_from_payload(pointer) };
        // SAFETY: the mixed-heap allocation always has a live header.
        let header = unsafe { read_header(block) };
        debug_assert!(!header.is_free(), "double free of mixed block");
        // SAFETY: `block`/`header` describe the live block being returned.
        unsafe { self.free_block(source, block, header) };
    }

    pub(crate) fn realloc_start(
        &mut self,
        source: &mut dyn PageSource,
        pointer: *mut u8,
        old_layout: Layout,
        new_layout: Layout,
    ) -> ReallocStart {
        if pointer.is_null() || old_layout.align() != new_layout.align() {
            return ReallocStart::Failed;
        }
        let old_dedicated = dedicated_len(old_layout);
        let new_dedicated = dedicated_len(new_layout);
        if old_dedicated.is_some() && old_dedicated == new_dedicated {
            return ReallocStart::InPlace(pointer);
        }
        if old_dedicated.is_none()
            && new_dedicated.is_none()
            && let Some(same) = self.realloc_mixed_in_place(source, pointer, old_layout, new_layout)
        {
            return ReallocStart::InPlace(same);
        }
        // Single consolidated fallback path for every regime transition and
        // moving resize. The old allocation stays live until the caller copies
        // outside the lock and frees it with the original layout.
        let replacement = self.alloc(source, new_layout);
        if replacement.is_null() {
            ReallocStart::Failed
        } else {
            ReallocStart::Move(replacement)
        }
    }

    fn alloc_dedicated(&mut self, source: &mut dyn PageSource, layout: Layout) -> *mut u8 {
        let Some(len) = dedicated_len(layout) else {
            return ptr::null_mut();
        };
        if len == LARGE && !self.spare.is_null() {
            let spare = self.spare;
            self.spare = ptr::null_mut();
            return spare;
        }
        if let Some(pointer) = source.map(len) {
            return pointer;
        }
        // Under pressure drain expendable cached mappings, then retry once
        // with the same minimum-sufficient dedicated length.
        self.drain_caches(source);
        source.map(len).unwrap_or(ptr::null_mut())
    }

    fn free_dedicated(&mut self, source: &mut dyn PageSource, pointer: *mut u8, len: usize) {
        if len == LARGE && self.spare.is_null() {
            self.spare = pointer;
            return;
        }
        let outcome = release_mapping(source, pointer, len);
        self.record_release(outcome);
    }

    fn record_release(&mut self, outcome: UnmapOutcome) {
        match outcome {
            UnmapOutcome::Released => {}
            UnmapOutcome::Failed => {
                self.release_failures = self.release_failures.saturating_add(1);
            }
            UnmapOutcome::Uncertain => {
                self.release_uncertain = self.release_uncertain.saturating_add(1);
            }
        }
    }

    fn alloc_mixed(&mut self, source: &mut dyn PageSource, layout: Layout) -> *mut u8 {
        let Some(need_units) = mixed_block_units(layout) else {
            return ptr::null_mut();
        };
        let align = effective_align(layout);
        // SAFETY: all bin/empty-list nodes are live free blocks owned by this heap.
        if let Some(pointer) = unsafe { self.take_from_bins_fast(need_units, align) } {
            return pointer;
        }
        // SAFETY: the empty list contains valid whole-extent free blocks.
        if let Some(pointer) = unsafe { self.take_from_empty(need_units, align) } {
            return pointer;
        }
        let Some(minimum) = minimum_extent_len(layout) else {
            // The refill length cannot be represented by the extent tags, so
            // do not map or drain caches. Still perform the exhaustive
            // existing-block rescue in case an owned block can satisfy it.
            // SAFETY: bin nodes are live owned free blocks.
            return unsafe { self.take_from_bins_rescue(need_units, align) }
                .unwrap_or(ptr::null_mut());
        };
        let preferred = self.preferred_extent_len(minimum);
        if let Some(pointer) = self.map_extent_len(source, layout, need_units, preferred) {
            return pointer;
        }
        if preferred != minimum
            && let Some(pointer) = self.map_extent_len(source, layout, need_units, minimum)
        {
            return pointer;
        }
        // Mapping failed or was refused. Before reporting failure, perform the
        // documented exhaustive rescue over every bin so a bounded fast-path
        // probe can never hide a suitable block under memory pressure.
        // SAFETY: bin nodes remain live owned free blocks.
        if let Some(pointer) = unsafe { self.take_from_bins_rescue(need_units, align) } {
            return pointer;
        }
        // Drain completely empty mixed extents and the dedicated spare, then
        // retry the minimum-sufficient refill once before reporting failure.
        self.drain_caches(source);
        self.map_extent_len(source, layout, need_units, minimum)
            .unwrap_or(ptr::null_mut())
    }

    /// Adaptive regular refill schedule: 4, 8, 16, then 32 KiB, never smaller
    /// than the page-rounded minimum sufficient for the request.
    ///
    /// Growth tracks currently mapped mixed-extent bytes, including cached
    /// empty extents, so retained 32 KiB extents do not make a burst restart
    /// at 16 KiB. Releasing spans reduces the tracked bytes; when all spans
    /// have left the next refill starts again at 4 KiB.
    fn preferred_extent_len(&self, minimum: usize) -> usize {
        let growth = if self.mixed_bytes == 0 {
            INITIAL_EXTENT
        } else {
            self.mixed_bytes
                .next_power_of_two()
                .clamp(INITIAL_EXTENT * 2, MAX_ADAPTIVE_EXTENT)
        };
        let desired = growth.max(minimum);
        round_up(desired, PAGE_SIZE).unwrap_or(minimum)
    }

    fn map_extent_len(
        &mut self,
        source: &mut dyn PageSource,
        layout: Layout,
        need_units: u32,
        len: usize,
    ) -> Option<*mut u8> {
        if validate_extent_len(len) != Some(len) {
            return None;
        }
        let chunk = source.map(len)?;
        // SAFETY: `map` returned a fresh page-aligned mapping of `len` bytes.
        let Some(header) = (unsafe { init_extent(chunk, len) }) else {
            // Invalid source contract: release once and abandon ownership.
            let outcome = release_mapping(source, chunk, len);
            self.record_release(outcome);
            return None;
        };
        self.mixed_extents = self.mixed_extents.saturating_add(1);
        self.mixed_bytes = self.mixed_bytes.saturating_add(len);
        let align = effective_align(layout);
        let Some(prefix) = placement_prefix(chunk, &header, need_units, align) else {
            // Defensive refusal: retain ownership under the bounded empty
            // cache rather than leaking or returning a bad pointer.
            // SAFETY: header initializes a whole-extent free block at `chunk`.
            unsafe { self.cache_empty_extent(source, chunk, &header) };
            return None;
        };
        // SAFETY: `chunk` is detached and `prefix`/`need_units` fit its block.
        Some(unsafe { self.allocate_from_detached(chunk, header, prefix, need_units) })
    }

    /// Release a detached whole-extent mapping and account for its outcome.
    fn release_extent(&mut self, source: &mut dyn PageSource, base: *mut u8, len: usize) {
        self.mixed_extents = self.mixed_extents.saturating_sub(1);
        self.mixed_bytes = self.mixed_bytes.saturating_sub(len);
        let outcome = release_mapping(source, base, len);
        self.record_release(outcome);
    }

    /// Cache a whole free extent within the 64 KiB retention budget, releasing
    /// excess or oversized extents immediately. The extent must be detached
    /// from every bin and list before this call.
    ///
    /// # Safety
    ///
    /// `block` must be a live, detached whole-extent free block whose header
    /// matches `header`.
    unsafe fn cache_empty_extent(
        &mut self,
        source: &mut dyn PageSource,
        block: *mut u8,
        header: &BlockHeader,
    ) {
        let len = header.span_bytes();
        debug_assert!(header.is_whole_extent() && header.is_free());
        if len > EMPTY_RETENTION_BUDGET {
            self.release_extent(source, block, len);
            return;
        }
        // SAFETY: block is a detached whole free extent.
        if unsafe { self.empty.insert(block) }.is_none() {
            self.release_extent(source, block, len);
            return;
        }
        while self.empty.bytes() > EMPTY_RETENTION_BUDGET {
            // SAFETY: nonempty list of live whole-extent free blocks.
            let Some(victim) = (unsafe { self.empty.smallest() }) else {
                break;
            };
            // SAFETY: victim is linked in the empty list.
            let victim_len = unsafe { self.empty.remove(victim) };
            self.release_extent(source, victim, victim_len);
        }
    }

    /// Drain every expendable cache: all completely empty mixed extents and
    /// the dedicated 64 KiB spare. Each mapping is detached before release;
    /// non-`Released` outcomes are abandoned and never relinked or retried.
    fn drain_caches(&mut self, source: &mut dyn PageSource) {
        // SAFETY: pop_head removes one live whole-extent free block.
        while let Some(block) = unsafe { self.empty.pop_head() } {
            // SAFETY: popped extent is still mapped until released below.
            let header = unsafe { read_header(block) };
            let len = header.span_bytes();
            debug_assert!(header.is_whole_extent());
            self.release_extent(source, block, len);
        }
        if !self.spare.is_null() {
            let spare = self.spare;
            self.spare = ptr::null_mut();
            let outcome = release_mapping(source, spare, LARGE);
            self.record_release(outcome);
        }
    }

    /// Bounded common-path bin search: at most `FAST_PROBES` nodes from the
    /// target bin and from the next nonempty larger bin.
    ///
    /// # Safety
    ///
    /// All nodes linked in bins must be live free blocks owned by this heap.
    unsafe fn take_from_bins_fast(&mut self, need_units: u32, align: usize) -> Option<*mut u8> {
        if self.bins.is_empty() {
            return None;
        }
        let target = bin_index(need_units);
        let mut cursor = self.bins.head(target);
        let mut probes = 0;
        while !cursor.is_null() && probes < FAST_PROBES {
            // SAFETY: `cursor` is a node from the bin list.
            let header = unsafe { read_header(cursor) };
            if header.size_units() >= need_units
                && let Some(prefix) = placement_prefix(cursor, &header, need_units, align)
            {
                // SAFETY: `cursor` is linked in `target` with this size.
                unsafe { self.bins.remove(cursor, header.size_units()) };
                // SAFETY: the detached free block fits this request.
                return Some(unsafe {
                    self.allocate_from_detached(cursor, header, prefix, need_units)
                });
            }
            // SAFETY: `cursor` is a live free node with links.
            cursor = unsafe { read_links(cursor) }.next;
            probes += 1;
        }
        if let Some(bin) = self.bins.next_nonempty_bin(target + 1) {
            let mut cursor = self.bins.head(bin);
            let mut probes = 0;
            while !cursor.is_null() && probes < FAST_PROBES {
                // SAFETY: `cursor` is linked in the selected bin.
                let header = unsafe { read_header(cursor) };
                if header.size_units() >= need_units
                    && let Some(prefix) = placement_prefix(cursor, &header, need_units, align)
                {
                    // SAFETY: `cursor` is linked with `header.size_units()`.
                    unsafe { self.bins.remove(cursor, header.size_units()) };
                    // SAFETY: the detached free block fits this request.
                    return Some(unsafe {
                        self.allocate_from_detached(cursor, header, prefix, need_units)
                    });
                }
                // SAFETY: `cursor` is a live free node with links.
                cursor = unsafe { read_links(cursor) }.next;
                probes += 1;
            }
        }
        None
    }

    /// Exhaustive rescue search across the target bin and all larger bins.
    ///
    /// This is only entered when mapping fresh memory failed (or a refill is
    /// needed under pressure), so it never penalises the normal path.
    ///
    /// # Safety
    ///
    /// All bin nodes must be live free blocks owned by this heap.
    unsafe fn take_from_bins_rescue(&mut self, need_units: u32, align: usize) -> Option<*mut u8> {
        let target = bin_index(need_units);
        for bin in target..BIN_COUNT {
            let mut cursor = self.bins.head(bin);
            while !cursor.is_null() {
                // SAFETY: `cursor` is a node of this bin.
                let header = unsafe { read_header(cursor) };
                if header.size_units() >= need_units
                    && let Some(prefix) = placement_prefix(cursor, &header, need_units, align)
                {
                    // SAFETY: `cursor` is linked in this bin with this size.
                    unsafe { self.bins.remove(cursor, header.size_units()) };
                    // SAFETY: detached block fits the request.
                    return Some(unsafe {
                        self.allocate_from_detached(cursor, header, prefix, need_units)
                    });
                }
                // SAFETY: `cursor` is a live free node with links.
                cursor = unsafe { read_links(cursor) }.next;
            }
        }
        None
    }

    /// Find the smallest fitting whole empty extent, detaching it from the
    /// cache.
    ///
    /// # Safety
    ///
    /// Empty-list entries must be live whole-extent free blocks.
    unsafe fn take_from_empty(&mut self, need_units: u32, align: usize) -> Option<*mut u8> {
        let mut cursor = self.empty.head();
        let mut best: Option<(*mut u8, BlockHeader, usize, usize)> = None;
        while !cursor.is_null() {
            // SAFETY: empty-list nodes are live whole-extent free blocks.
            let header = unsafe { read_header(cursor) };
            if let Some(prefix) = placement_prefix(cursor, &header, need_units, align) {
                let len = header.span_bytes();
                if best.is_none_or(|(_, _, _, best_len)| len < best_len) {
                    best = Some((cursor, header, prefix, len));
                }
            }
            // SAFETY: `cursor` is a live empty-list node with links.
            cursor = unsafe { read_links(cursor) }.next;
        }
        let (block, header, prefix, _) = best?;
        // SAFETY: `block` is linked in the empty list.
        let len = unsafe { self.empty.remove(block) };
        debug_assert_eq!(len, header.span_bytes());
        // SAFETY: the extent is detached and its whole span is free.
        Some(unsafe { self.allocate_from_detached(block, header, prefix, need_units) })
    }

    /// Split a detached free block and return its payload pointer.
    ///
    /// # Safety
    ///
    /// `block` must be a detached free block of `header.size_units()` units
    /// with a valid header; `prefix_bytes` must be a placement offset
    /// previously accepted by [`placement_prefix`].
    unsafe fn allocate_from_detached(
        &mut self,
        block: *mut u8,
        header: BlockHeader,
        prefix_bytes: usize,
        need_units: u32,
    ) -> *mut u8 {
        let prefix_units = bytes_to_units(prefix_bytes).expect("aligned prefix is 16-byte units");
        let old_units = header.size_units();
        debug_assert!(prefix_units + need_units <= old_units);
        let remaining = old_units - prefix_units;
        let tail_units = remaining - need_units;
        let alloc_units = if tail_units < MIN_BLOCK_UNITS {
            remaining
        } else {
            need_units
        };
        // SAFETY: `prefix_bytes` stays inside the detached live free block.
        let alloc_block = unsafe { block.add(prefix_bytes) };
        let alloc_offset = header.offset_units + prefix_units;
        let live_prev = if prefix_units == 0 {
            header.prev_units
        } else {
            prefix_units
        };
        let live_header = BlockHeader::new(
            alloc_units,
            live_prev,
            alloc_offset,
            header.span_units,
            false,
        );
        // SAFETY: `alloc_block` is inside the owned extent and has room for a header.
        unsafe { write_header(alloc_block, live_header) };

        if prefix_units > 0 {
            debug_assert!(prefix_units >= MIN_BLOCK_UNITS);
            let prefix_header = BlockHeader::new(
                prefix_units,
                header.prev_units,
                header.offset_units,
                header.span_units,
                true,
            );
            // SAFETY: prefix lies at the start of the detached free block.
            unsafe { write_header(block, prefix_header) };
            // SAFETY: prefix is a detached free block of `prefix_units`.
            unsafe { self.bins.insert(block, prefix_units) };
        }

        let suffix_units = old_units - prefix_units - alloc_units;
        if suffix_units >= MIN_BLOCK_UNITS {
            // SAFETY: suffix starts inside the same owned extent after the live block.
            let suffix_block = unsafe { alloc_block.add(units_to_bytes(alloc_units)) };
            let suffix_header = BlockHeader::new(
                suffix_units,
                alloc_units,
                alloc_offset + alloc_units,
                header.span_units,
                true,
            );
            // SAFETY: suffix has room for its header and link payload.
            unsafe { write_header(suffix_block, suffix_header) };
            // SAFETY: suffix is detached and may join the free bins.
            unsafe { self.bins.insert(suffix_block, suffix_units) };
        } else {
            debug_assert_eq!(suffix_units, 0);
        }

        let old_end = header.offset_units + old_units;
        if old_end < header.span_units {
            // SAFETY: the following block starts inside the same extent.
            let follow = unsafe { block.add(units_to_bytes(old_units)) };
            // SAFETY: following block header is live.
            let mut follow_header = unsafe { read_header(follow) };
            follow_header.prev_units = if suffix_units >= MIN_BLOCK_UNITS {
                suffix_units
            } else {
                alloc_units
            };
            // SAFETY: update boundary tag in the live following block.
            unsafe { write_header(follow, follow_header) };
        }

        // SAFETY: payload lies after the live header in the same owned extent.
        unsafe { payload_ptr(alloc_block) }
    }

    /// Return a allocated/free-split block to bins or the empty-extent cache,
    /// coalescing immediately with same-extent free neighbours.
    ///
    /// # Safety
    ///
    /// `block` must be an owned block whose header fields describe its live
    /// (or freshly split free) extent range.
    unsafe fn free_block(
        &mut self,
        source: &mut dyn PageSource,
        mut block: *mut u8,
        mut header: BlockHeader,
    ) {
        // SAFETY: `block`/`header` describe an owned block in one live extent.
        if let Some(previous) = unsafe { prev_block(block, &header) } {
            // SAFETY: previous lies inside the same owned extent.
            let previous_header = unsafe { read_header(previous) };
            if previous_header.is_free() && same_extent(previous, &previous_header, block, &header)
            {
                let Some(merged) = previous_header
                    .size_units()
                    .checked_add(header.size_units())
                else {
                    return;
                };
                debug_assert!(!previous_header.is_whole_extent());
                // SAFETY: adjacent free block is linked in a bin.
                unsafe { self.bins.remove(previous, previous_header.size_units()) };
                header.set_size_units(merged);
                header.prev_units = previous_header.prev_units;
                header.offset_units = previous_header.offset_units;
                header.span_units = previous_header.span_units;
                block = previous;
            }
        }

        // SAFETY: `block`/`header` start inside one live extent.
        if let Some(next) = unsafe { next_block(block, &header) } {
            // SAFETY: next lies inside the same owned extent.
            let next_header = unsafe { read_header(next) };
            if next_header.is_free() && same_extent(block, &header, next, &next_header) {
                let Some(merged) = header.size_units().checked_add(next_header.size_units()) else {
                    return;
                };
                debug_assert!(!next_header.is_whole_extent());
                // SAFETY: adjacent free block is linked in a bin.
                unsafe { self.bins.remove(next, next_header.size_units()) };
                header.set_size_units(merged);
            }
        }

        header.set_free(true);
        let end = header
            .offset_units
            .checked_add(header.size_units())
            .expect("validated block end");
        if end < header.span_units {
            // SAFETY: following block lies inside the same extent.
            let follow = unsafe { block.add(header.size_bytes()) };
            // SAFETY: following block header is live.
            let mut follow_header = unsafe { read_header(follow) };
            debug_assert_eq!(follow_header.offset_units, end);
            follow_header.prev_units = header.size_units();
            // SAFETY: update following block previous-length boundary tag.
            unsafe { write_header(follow, follow_header) };
        }
        // SAFETY: final merged block starts at `block` inside the owned extent.
        unsafe { write_header(block, header) };

        if header.is_whole_extent() {
            // SAFETY: whole extent is detached and fully free.
            unsafe { self.cache_empty_extent(source, block, &header) };
        } else {
            // SAFETY: detached partial free block with room for links.
            unsafe { self.bins.insert(block, header.size_units()) };
        }
    }

    fn realloc_mixed_in_place(
        &mut self,
        source: &mut dyn PageSource,
        pointer: *mut u8,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Option<*mut u8> {
        let new_units = mixed_block_units(new_layout)?;
        let _old_units = mixed_block_units(old_layout)?;
        // SAFETY: pointer is a live mixed-heap payload with a valid header.
        let block = unsafe { block_from_payload(pointer) };
        // SAFETY: live mixed-heap block header.
        let header = unsafe { read_header(block) };
        debug_assert!(!header.is_free());

        if new_units <= header.size_units() {
            let remainder_units = header.size_units() - new_units;
            if remainder_units >= MIN_BLOCK_UNITS {
                let mut live_header = header;
                live_header.set_size_units(new_units);
                // SAFETY: shrink keeps the live block at `block`.
                unsafe { write_header(block, live_header) };
                // SAFETY: split point stays inside the live extent.
                let remainder_block = unsafe { block.add(units_to_bytes(new_units)) };
                let remainder_header = BlockHeader::new(
                    remainder_units,
                    new_units,
                    header.offset_units + new_units,
                    header.span_units,
                    true,
                );
                // SAFETY: newly split remainder is owned and coalesces forward.
                unsafe { self.free_block(source, remainder_block, remainder_header) };
            }
            return Some(pointer);
        }

        // Grow in place into the immediately following same-extent free block.
        // SAFETY: next_block stays inside the live extent.
        if let Some(next) = unsafe { next_block(block, &header) } {
            // SAFETY: next header is live inside the same extent.
            let next_header = unsafe { read_header(next) };
            if next_header.is_free()
                && same_extent(block, &header, next, &next_header)
                && let Some(combined) = header.size_units().checked_add(next_header.size_units())
                && combined >= new_units
            {
                debug_assert!(!next_header.is_whole_extent());
                // SAFETY: next is a free block in a bin.
                unsafe { self.bins.remove(next, next_header.size_units()) };
                let remainder_units = combined - new_units;
                let alloc_units = if remainder_units < MIN_BLOCK_UNITS {
                    combined
                } else {
                    new_units
                };
                let mut live_header = header;
                live_header.set_size_units(alloc_units);
                // SAFETY: grown live block remains at `block`.
                unsafe { write_header(block, live_header) };
                if remainder_units >= MIN_BLOCK_UNITS {
                    // SAFETY: remainder starts after the grown live block.
                    let remainder_block = unsafe { block.add(units_to_bytes(alloc_units)) };
                    let remainder_header = BlockHeader::new(
                        remainder_units,
                        alloc_units,
                        header.offset_units + alloc_units,
                        header.span_units,
                        true,
                    );
                    // SAFETY: remainder has header and link space.
                    unsafe { write_header(remainder_block, remainder_header) };
                    let end = header.offset_units + combined;
                    if end < header.span_units {
                        // SAFETY: following block lies inside the same extent.
                        let follow = unsafe { block.add(units_to_bytes(combined)) };
                        // SAFETY: following block header is live.
                        let mut follow_header = unsafe { read_header(follow) };
                        follow_header.prev_units = remainder_units;
                        // SAFETY: update following boundary tag.
                        unsafe { write_header(follow, follow_header) };
                    }
                    // SAFETY: detached partial free remainder joins its bin.
                    unsafe { self.bins.insert(remainder_block, remainder_units) };
                } else {
                    let end = header.offset_units + combined;
                    if end < header.span_units {
                        // SAFETY: following block lies inside the same extent.
                        let follow = unsafe { block.add(units_to_bytes(combined)) };
                        // SAFETY: following block header is live.
                        let mut follow_header = unsafe { read_header(follow) };
                        follow_header.prev_units = combined;
                        // SAFETY: update following boundary tag.
                        unsafe { write_header(follow, follow_header) };
                    }
                }
                return Some(pointer);
            }
        }
        None
    }

    /// Test helper: verify bitmap/bins/list structural consistency.
    #[cfg(test)]
    pub(crate) fn check_invariants(&self) {
        let mut seen = 0usize;
        for bin in 0..BIN_COUNT {
            let head = self.bins.head(bin);
            assert_eq!(
                self.bins.mask() & (1u64 << bin) != 0,
                !head.is_null(),
                "mask/head mismatch in bin {bin}"
            );
            let mut previous: *mut u8 = ptr::null_mut();
            let mut cursor = head;
            while !cursor.is_null() {
                // SAFETY: test invariant walk only touches allocator-owned nodes.
                let header = unsafe { read_header(cursor) };
                assert!(header.is_free(), "live block in free bin {bin}");
                assert!(!header.is_whole_extent(), "whole extent in bins");
                assert_eq!(bin_index(header.size_units()), bin);
                // SAFETY: cursor is a live linked free block.
                let links = unsafe { read_links(cursor) };
                assert_eq!(links.prev, previous, "back-link mismatch in bin {bin}");
                previous = cursor;
                cursor = links.next;
                seen += 1;
                assert!(seen < 1_000_000, "cycle or runaway bin list");
            }
        }
        let mut previous: *mut u8 = ptr::null_mut();
        let mut cursor = self.empty.head();
        let mut count = 0usize;
        let mut bytes = 0usize;
        while !cursor.is_null() {
            // SAFETY: empty-list nodes are live whole-extent free blocks.
            let header = unsafe { read_header(cursor) };
            assert!(header.is_free() && header.is_whole_extent());
            // SAFETY: cursor is a live empty-list node.
            let links = unsafe { read_links(cursor) };
            assert_eq!(links.prev, previous);
            previous = cursor;
            cursor = links.next;
            count += 1;
            bytes += header.span_bytes();
            assert!(count < 1_000_000, "cycle or runaway empty-extent list");
        }
        assert_eq!(count, self.empty.count());
        assert_eq!(bytes, self.empty.bytes());
    }

    /// Test helper: walk every physical block of `mappings` (all allocator-owned
    /// mixed extents), verify boundary tags and reconcile every free block with
    /// exactly one bin or empty-list membership.
    #[cfg(test)]
    pub(crate) fn check_physical(&self, mappings: &[(usize, usize)]) {
        self.check_invariants();
        let mut bin_nodes = Vec::new();
        for bin in 0..BIN_COUNT {
            let mut cursor = self.bins.head(bin);
            while !cursor.is_null() {
                bin_nodes.push(cursor as usize);
                // SAFETY: bin nodes are live linked free blocks.
                cursor = unsafe { read_links(cursor) }.next;
            }
        }
        let mut empty_nodes = Vec::new();
        let mut cursor = self.empty.head();
        while !cursor.is_null() {
            empty_nodes.push(cursor as usize);
            // SAFETY: empty-list nodes are live linked whole-extent blocks.
            cursor = unsafe { read_links(cursor) }.next;
        }

        let mut physical_partial = Vec::new();
        let mut physical_whole = Vec::new();
        let mut total_bytes = 0usize;
        for &(base, len) in mappings {
            assert!(base != 0 && base.is_multiple_of(PAGE_SIZE));
            assert!(len >= MIN_BLOCK && len.is_multiple_of(PAGE_SIZE));
            total_bytes = total_bytes.checked_add(len).expect("mapping byte sum");
            let base_pointer = core::ptr::with_exposed_provenance_mut::<u8>(base);
            // SAFETY: test callers pass exact live extents from their source;
            // the base header was initialized by `init_extent`.
            let first = unsafe { read_header(base_pointer) };
            assert_eq!(first.offset_units, 0, "extent base offset");
            assert_eq!(first.prev_units, 0, "extent base prev length");
            assert_eq!(first.span_bytes(), len, "extent span mismatch");
            let mut offset_units = 0u32;
            let mut prev_units = 0u32;
            let mut prev_free = false;
            let mut block_count = 0usize;
            loop {
                // SAFETY: `offset_units` is inside the live extent.
                let block = unsafe { base_pointer.add(units_to_bytes(offset_units)) };
                // SAFETY: block headers are initialized along the extent chain.
                let header = unsafe { read_header(block) };
                assert_eq!(header.offset_units, offset_units);
                assert_eq!(header.prev_units, prev_units);
                assert_eq!(header.span_units, first.span_units);
                let next_offset = offset_units
                    .checked_add(header.size_units())
                    .expect("block end offset");
                assert!(
                    next_offset <= header.span_units,
                    "block overruns extent: {next_offset} > {}",
                    header.span_units
                );
                if header.is_free() {
                    assert!(
                        !prev_free,
                        "adjacent free blocks remain at offset {offset_units}"
                    );
                    if header.is_whole_extent() {
                        assert_eq!(offset_units, 0);
                        physical_whole.push(base);
                    } else {
                        physical_partial.push(block as usize);
                    }
                }
                prev_free = header.is_free();
                prev_units = header.size_units();
                offset_units = next_offset;
                block_count += 1;
                assert!(
                    block_count <= len / MIN_BLOCK + 1,
                    "runaway physical block chain"
                );
                if offset_units == header.span_units {
                    break;
                }
            }
            assert_eq!(offset_units, first.span_units, "extent not fully covered");
        }
        assert_eq!(
            total_bytes, self.mixed_bytes,
            "mapped mixed bytes differ from heap accounting"
        );
        assert_eq!(
            mappings.len(),
            self.mixed_extents,
            "mapping count differs from heap accounting"
        );

        bin_nodes.sort_unstable();
        physical_partial.sort_unstable();
        assert_eq!(
            bin_nodes, physical_partial,
            "physical free blocks do not match bin membership exactly"
        );
        for pair in bin_nodes.windows(2) {
            assert!(pair[0] < pair[1], "duplicate block in bins");
        }
        empty_nodes.sort_unstable();
        physical_whole.sort_unstable();
        assert_eq!(
            empty_nodes, physical_whole,
            "physical whole extents do not match empty-list membership exactly"
        );
        for pair in empty_nodes.windows(2) {
            assert!(pair[0] < pair[1], "duplicate extent in empty list");
        }
    }

    #[cfg(test)]
    pub(crate) fn empty_bytes(&self) -> usize {
        self.empty.bytes()
    }

    #[cfg(test)]
    pub(crate) fn empty_count(&self) -> usize {
        self.empty.count()
    }

    #[cfg(test)]
    pub(crate) fn mapped_extents(&self) -> usize {
        self.mixed_extents
    }

    #[cfg(test)]
    pub(crate) fn release_failures(&self) -> usize {
        self.release_failures
    }

    #[cfg(test)]
    pub(crate) fn release_uncertain(&self) -> usize {
        self.release_uncertain
    }

    #[cfg(test)]
    pub(crate) fn spare_present(&self) -> bool {
        !self.spare.is_null()
    }
}

/// Compute the prefix bytes needed for an aligned payload inside a free block.
fn placement_prefix(
    block: *mut u8,
    header: &BlockHeader,
    need_units: u32,
    align: usize,
) -> Option<usize> {
    let (prefix, _start) = aligned_block_offset(block.addr(), align)?;
    let prefix_units = bytes_to_units(prefix)?;
    let total = prefix_units.checked_add(need_units)?;
    if total <= header.size_units() {
        Some(prefix)
    } else {
        None
    }
}

#[cfg(test)]
#[path = "heap_ut.rs"]
mod tests;
