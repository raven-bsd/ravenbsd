// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Virtual-memory-area tree.
//!
//! This crate is pure and allocation-only (`alloc`): the kernel links it to track user mappings
//! without trusting any range or length. Every operation checks page alignment, the configured
//! address range, arithmetic overflow and W^X before changing anything. Insertions are kept sorted
//! by address; removals and protection changes split partially covered areas and adjust
//! `Initfs` backing offsets so a later copy-on-write fault can still find the file page. Each area
//! also records the maximum protections authorized when it was created, so a later `protect`
//! cannot widen a mapping beyond its original authority.
//!
//! The crate contains no unsafe code.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;
use core::ops::Range;

/// Page size used by every VMA range.
pub const PAGE_SIZE: u64 = 4096;

/// Where the contents of a VMA come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backing {
    /// Process-owned anonymous frames.
    Anonymous,
    /// A private, copy-on-write mapping of initfs bytes at `offset`.
    Initfs {
        /// Byte offset of the first page inside the initfs image.
        offset: u64,
    },
}

/// Why a VMA operation was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmaError {
    /// The requested range overlaps an existing area.
    Overlap,
    /// The range is outside the tree's configured address range.
    OutOfRange,
    /// The start or length is not a multiple of [`PAGE_SIZE`].
    Misaligned,
    /// The length is zero.
    ZeroLength,
    /// The protections would allow both writes and execution.
    WriteExecute,
    /// A protection bit outside `READ | WRITE | EXEC` was supplied.
    InvalidProtection,
    /// The requested protection exceeds the area's creation ceiling.
    AuthorityExceeded,
    /// A range that must be fully mapped contains a hole.
    Unmapped,
    /// Required replacement storage could not be reserved before mutation.
    OutOfMemory,
}

/// Work done by one [`Vmas::protect`] call.
///
/// The tree keeps its entries sorted, so a protection change only needs the slice that
/// intersects the requested range. `examined` counts the entries that slice walk inspected and
/// `planned`/`reserved` describe the temporary replacement vector (`reserved * size_of::<Vma>()`
/// bytes). A whole-table rebuild reports the whole table in all three counters, which is what the
/// host and guest measurements assert against.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProtectStats {
    /// Entries the affected-slice walk inspected.
    pub examined: usize,
    /// Entries materialized in the temporary replacement vector.
    pub planned: usize,
    /// Entries the temporary replacement vector reserved.
    pub reserved: usize,
}

/// One contiguous virtual-memory area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vma {
    start: u64,
    len: u64,
    prot: u8,
    /// Maximum protections authorized when the mapping was created
    /// (NetBSD `uvm_map_entry.max_protection`). A later `protect` cannot exceed it.
    max_prot: u8,
    backing: Backing,
}

impl Vma {
    /// First virtual address.
    pub const fn start(self) -> u64 {
        self.start
    }

    /// One past the last virtual address.
    pub const fn end(self) -> u64 {
        self.start + self.len
    }

    /// Length in bytes (a positive multiple of [`PAGE_SIZE`]).
    pub const fn len(self) -> u64 {
        self.len
    }

    /// VMAs are never empty; present for API symmetry with containers.
    pub const fn is_empty(self) -> bool {
        false
    }

    /// RavenBSD protection bits.
    pub const fn prot(self) -> u8 {
        self.prot
    }

    /// Maximum protections authorized when the mapping was created.
    pub const fn max_prot(self) -> u8 {
        self.max_prot
    }

    /// Where the contents come from.
    pub const fn backing(self) -> Backing {
        self.backing
    }

    /// True when `address` lies in this area.
    pub const fn contains(self, address: u64) -> bool {
        address >= self.start && address < self.end()
    }
}

/// A sorted collection of non-overlapping VMAs inside one address range.
#[derive(Clone, Debug)]
pub struct Vmas {
    range: Range<u64>,
    entries: Vec<Vma>,
}

impl Vmas {
    /// Create an empty tree confined to `range`.
    ///
    /// The range is not validated here; every insert is checked against it. The kernel passes
    /// `USER_MIN..USER_END`.
    pub fn new(range: Range<u64>) -> Self {
        Self {
            range,
            entries: Vec::new(),
        }
    }

    /// The configured address range.
    pub fn range(&self) -> Range<u64> {
        self.range.clone()
    }

    /// Reserve table storage before a fallible image construction step.
    pub fn try_reserve(
        &mut self,
        additional: usize,
    ) -> Result<(), alloc::collections::TryReserveError> {
        self.entries.try_reserve(additional)
    }

    /// Insert a new area with the full protection set as its creation ceiling.
    ///
    /// Overlapping any existing area is [`VmaError::Overlap`].
    pub fn insert(
        &mut self,
        start: u64,
        len: u64,
        prot: u8,
        backing: Backing,
    ) -> Result<(), VmaError> {
        self.insert_with_max(start, len, prot, 0b111, backing)
    }

    /// Insert a new area recording `max_prot` as the ceiling for later `protect` calls.
    pub fn insert_with_max(
        &mut self,
        start: u64,
        len: u64,
        prot: u8,
        max_prot: u8,
        backing: Backing,
    ) -> Result<(), VmaError> {
        let end = self.check_span(start, len)?;
        check_prot(prot)?;
        check_ceiling(prot, max_prot)?;
        if self
            .entries
            .iter()
            .any(|vma| vma.start < end && start < vma.end())
        {
            return Err(VmaError::Overlap);
        }
        let index = self
            .entries
            .iter()
            .position(|vma| vma.start > start)
            .unwrap_or(self.entries.len());
        self.entries.insert(
            index,
            Vma {
                start,
                len,
                prot,
                max_prot,
                backing,
            },
        );
        Ok(())
    }

    /// Reserve any replacement growth required by removing `start..start + len`.
    ///
    /// A removal splitting one area into both a left and a right fragment grows the table by one
    /// entry. Callers that perform a retirement or page-table mutation first invoke this before
    /// the destructive step so allocation failure cannot interrupt an owned transition. The
    /// subsequent [`Self::remove`] then performs no allocation for the reserved split.
    pub fn prepare_remove(&mut self, start: u64, len: u64) -> Result<(), VmaError> {
        if len == 0 {
            return Ok(());
        }
        let end = self.check_span(start, len)?;
        let first = self.entries.partition_point(|vma| vma.end() <= start);
        let last = first + self.entries[first..].partition_point(|vma| vma.start < end);
        if first < last {
            let first_vma = self.entries[first];
            let last_vma = self.entries[last - 1];
            let left = usize::from(first_vma.start < start);
            let right = usize::from(last_vma.end() > end);
            let replacement = left.saturating_add(right);
            let removed = last.saturating_sub(first);
            if replacement > removed {
                #[cfg(test)]
                if remove_reservation_failed() {
                    return Err(VmaError::OutOfMemory);
                }
                self.entries
                    .try_reserve(replacement - removed)
                    .map_err(|_| VmaError::OutOfMemory)?;
            }
        }
        Ok(())
    }

    /// Remove the intersection of `start..start + len` with the tree, splitting areas on both
    /// sides. Removing a range with no mapped pages is a no-op.
    ///
    /// Only the intersecting slice of the sorted table is replaced in place, so an unmap that
    /// matches whole areas neither reallocates the table nor copies the entries outside the
    /// range. This is the traversal NetBSD `uvm_unmap_remove` uses: clip the first entry, then
    /// walk only the entries that start before `end`. Returns the number of entries touched.
    pub fn remove(&mut self, start: u64, len: u64) -> Result<usize, VmaError> {
        if len == 0 {
            return Ok(0);
        }
        let end = self.check_span(start, len)?;
        self.prepare_remove(start, len)?;
        let first = self.entries.partition_point(|vma| vma.end() <= start);
        let last = first + self.entries[first..].partition_point(|vma| vma.start < end);
        if first < last {
            let first_vma = self.entries[first];
            let last_vma = self.entries[last - 1];
            let left = (first_vma.start < start).then(|| Vma {
                len: start - first_vma.start,
                ..first_vma
            });
            let right = (last_vma.end() > end).then(|| Vma {
                start: end,
                len: last_vma.end() - end,
                backing: shift_backing(last_vma.backing, end - last_vma.start),
                ..last_vma
            });
            self.replace_range(first, last, left, right);
        }
        Ok(last - first)
    }

    /// Replace `first..last` with up to two fragments without allocating.
    ///
    /// Capacity for any net growth must be reserved by the caller (`prepare_remove` or the
    /// protection path). Draining and inserting within the reserved capacity moves the tail
    /// directly and avoids `Vec::splice`'s temporary allocation for a non-exact-length iterator.
    fn replace_range(&mut self, first: usize, last: usize, left: Option<Vma>, right: Option<Vma>) {
        if first >= last {
            return;
        }
        let replaced = last.saturating_sub(first);
        let replacement = usize::from(left.is_some()).saturating_add(usize::from(right.is_some()));
        let new_len = self
            .entries
            .len()
            .saturating_sub(replaced)
            .saturating_add(replacement);
        debug_assert!(
            new_len <= self.entries.capacity(),
            "replacement capacity must be reserved before mutation"
        );
        self.entries.drain(first..last);
        let mut index = first;
        if let Some(left) = left {
            self.entries.insert(index, left);
            index = index.saturating_add(1);
        }
        if let Some(right) = right {
            self.entries.insert(index, right);
        }
    }

    /// Check that `start..start + len` can be changed to `prot` without exceeding any
    /// intersecting area's creation ceiling. No state is changed.
    pub fn check_protect(&self, start: u64, len: u64, prot: u8) -> Result<(), VmaError> {
        if len == 0 {
            return Ok(());
        }
        let end = self.check_span(start, len)?;
        check_prot(prot)?;
        // The first cell whose end is past `start`; everything before it cannot intersect.
        let first = self.entries.partition_point(|vma| vma.end() <= start);
        let last = first
            + self
                .entries
                .get(first..)
                .map_or(0, |rest| rest.partition_point(|vma| vma.start < end));
        if self
            .entries
            .get(first..last)
            .is_some_and(|slice| slice.iter().any(|vma| prot & !vma.max_prot != 0))
        {
            return Err(VmaError::AuthorityExceeded);
        }
        Ok(())
    }

    /// Change the protection of the intersection of `start..start + len`, splitting areas as
    /// needed.
    ///
    /// Traversal follows NetBSD `sys/uvm/uvm_map.c::uvm_map_protect` (BSD-3-Clause, revision
    /// `36eddebcc36cb0775aa2962005b9c05419a6ff01`): locate the first intersecting entry with a
    /// predecessor lookup, clip only the entries whose start is before `end`, and replace only
    /// that slice. Raven keeps its sorted vector; no donor source is copied.
    pub fn protect(&mut self, start: u64, len: u64, prot: u8) -> Result<ProtectStats, VmaError> {
        if len == 0 {
            return Ok(ProtectStats::default());
        }
        check_prot(prot)?;
        self.check_protect(start, len, prot)?;
        let end = self.check_span(start, len)?;
        let first = self.entries.partition_point(|vma| vma.end() <= start);
        let last = first
            + self
                .entries
                .get(first..)
                .map_or(0, |rest| rest.partition_point(|vma| vma.start < end));
        let Some(affected) = self.entries.get(first..last) else {
            return Err(VmaError::OutOfRange);
        };
        if affected.is_empty() {
            return Ok(ProtectStats::default());
        }
        let mut next = Vec::with_capacity(affected.len().saturating_add(2));
        for vma in affected {
            let overlap_start = vma.start.max(start);
            let overlap_end = vma.end().min(end);
            if vma.start < overlap_start {
                next.push(Vma {
                    len: overlap_start - vma.start,
                    ..*vma
                });
            }
            next.push(Vma {
                start: overlap_start,
                len: overlap_end - overlap_start,
                prot,
                max_prot: vma.max_prot,
                backing: shift_backing(vma.backing, overlap_start - vma.start),
            });
            if vma.end() > overlap_end {
                next.push(Vma {
                    start: overlap_end,
                    len: vma.end() - overlap_end,
                    backing: shift_backing(vma.backing, overlap_end - vma.start),
                    ..*vma
                });
            }
        }
        let planned = next.len();
        let reserved = next.capacity();
        let removed = last.saturating_sub(first);
        if planned > removed {
            self.entries.reserve(planned - removed);
        }
        self.entries.drain(first..last);
        let mut index = first;
        for vma in next {
            self.entries.insert(index, vma);
            index = index.saturating_add(1);
        }
        Ok(ProtectStats {
            examined: last - first,
            planned,
            reserved,
        })
    }

    /// The area containing `address`, if any.
    pub fn find(&self, address: u64) -> Option<Vma> {
        self.find_examined(address).0
    }

    /// The area containing `address` and the number of entries the lookup inspected.
    ///
    /// The sorted table is searched with the predecessor lookup NetBSD
    /// `sys/uvm/uvm_map.c::uvm_map_lookup_entry` uses, so a sparse table costs a logarithmic
    /// number of probes instead of a linear scan. The count is the diagnostic the host tests and
    /// the kernel trace use to prove the scan does not restart from the front.
    pub fn find_examined(&self, address: u64) -> (Option<Vma>, usize) {
        let mut low = 0usize;
        let mut high = self.entries.len();
        let mut examined = 0usize;
        while low < high {
            let middle = low + (high - low) / 2;
            examined = examined.saturating_add(1);
            if self
                .entries
                .get(middle)
                .is_some_and(|vma| vma.end() <= address)
            {
                low = middle.saturating_add(1);
            } else {
                high = middle;
            }
        }
        match self.entries.get(low) {
            Some(vma) if vma.contains(address) => (Some(*vma), examined),
            _ => (None, examined),
        }
    }

    /// First page-aligned free range of `len` bytes at or above `hint`, aligned to `align`.
    ///
    /// `align` is raised to at least [`PAGE_SIZE`] and must be a power of two.
    pub fn find_free(&self, len: u64, hint: u64, align: u64) -> Option<u64> {
        self.find_free_examined(len, hint, align)
            .map(|(address, _)| address)
    }

    /// First free range of `len` bytes at or above `hint`, and the number of areas examined.
    ///
    /// The search advances one cursor through the sorted table, so an area is examined at most
    /// once per call and a fragmented map is walked once (NetBSD `uvm_map_findspace` advances
    /// by `entry->next`). The examined count is the diagnostic the kernel and the host tests use
    /// to prove the search never restarts from the front.
    pub fn find_free_examined(&self, len: u64, hint: u64, align: u64) -> Option<(u64, usize)> {
        if len == 0 || !len.is_multiple_of(PAGE_SIZE) {
            return None;
        }
        if align != 0 && !align.is_power_of_two() {
            return None;
        }
        let align = align.max(PAGE_SIZE);
        let mut candidate = align_up(hint.max(self.range.start), align)?;
        if candidate < self.range.start {
            candidate = align_up(self.range.start, align)?;
        }
        let mut index = 0usize;
        let mut examined = 0usize;
        loop {
            let end = candidate.checked_add(len)?;
            if end > self.range.end {
                return None;
            }
            while let Some(vma) = self.entries.get(index) {
                if vma.end() > candidate {
                    break;
                }
                index = index.saturating_add(1);
                examined = examined.saturating_add(1);
            }
            let Some(vma) = self.entries.get(index) else {
                return Some((candidate, examined));
            };
            examined = examined.saturating_add(1);
            if vma.start >= end {
                return Some((candidate, examined));
            }
            candidate = align_up(vma.end(), align)?;
            index = index.saturating_add(1);
        }
    }

    /// True when `start..start + len` is inside the tree's range and overlaps nothing.
    pub fn is_free(&self, start: u64, len: u64) -> bool {
        let Ok(end) = self.check_span(start, len) else {
            return false;
        };
        !self
            .entries
            .iter()
            .any(|vma| vma.start < end && start < vma.end())
    }

    /// True when every page of `start..start + len` is covered by a VMA.
    pub fn is_fully_mapped(&self, start: u64, len: u64) -> bool {
        if len == 0 {
            return false;
        }
        let Ok(end) = self.check_span(start, len) else {
            return false;
        };
        let mut cursor = start;
        for vma in &self.entries {
            if vma.end() <= cursor {
                continue;
            }
            if vma.start > cursor {
                return false;
            }
            cursor = vma.end();
            if cursor >= end {
                return true;
            }
        }
        false
    }

    /// Number of areas.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when there are no areas.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Areas in ascending address order.
    pub fn iter(&self) -> impl Iterator<Item = &Vma> {
        self.entries.iter()
    }

    fn check_span(&self, start: u64, len: u64) -> Result<u64, VmaError> {
        if len == 0 {
            return Err(VmaError::ZeroLength);
        }
        if !start.is_multiple_of(PAGE_SIZE) || !len.is_multiple_of(PAGE_SIZE) {
            return Err(VmaError::Misaligned);
        }
        let end = start.checked_add(len).ok_or(VmaError::OutOfRange)?;
        if start < self.range.start || end > self.range.end {
            return Err(VmaError::OutOfRange);
        }
        Ok(end)
    }
}

fn check_prot(prot: u8) -> Result<(), VmaError> {
    if prot & !0b111 != 0 {
        return Err(VmaError::InvalidProtection);
    }
    if prot & 0b010 != 0 && prot & 0b100 != 0 {
        return Err(VmaError::WriteExecute);
    }
    Ok(())
}

fn check_ceiling(prot: u8, max_prot: u8) -> Result<(), VmaError> {
    if max_prot & !0b111 != 0 || prot & !max_prot != 0 {
        return Err(VmaError::AuthorityExceeded);
    }
    Ok(())
}

fn shift_backing(backing: Backing, delta: u64) -> Backing {
    match backing {
        Backing::Anonymous => Backing::Anonymous,
        Backing::Initfs { offset } => Backing::Initfs {
            offset: offset.saturating_add(delta),
        },
    }
}

fn align_up(value: u64, align: u64) -> Option<u64> {
    value
        .checked_add(align.checked_sub(1)?)
        .map(|rounded| rounded & !(align - 1))
}

#[cfg(test)]
static FAIL_REMOVE_RESERVATION: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub(crate) fn arm_remove_reservation_failure() {
    FAIL_REMOVE_RESERVATION.store(true, core::sync::atomic::Ordering::Release);
}

#[cfg(test)]
pub(crate) fn disarm_remove_reservation_failure() {
    FAIL_REMOVE_RESERVATION.store(false, core::sync::atomic::Ordering::Release);
}

#[cfg(test)]
fn remove_reservation_failed() -> bool {
    FAIL_REMOVE_RESERVATION.swap(false, core::sync::atomic::Ordering::AcqRel)
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;

#[cfg(test)]
#[path = "exception_ownership_ut.rs"]
mod exception_ownership_tests;
