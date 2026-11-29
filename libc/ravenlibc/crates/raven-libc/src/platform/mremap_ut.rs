// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Host tests for the `mremap` decision and move path.

use super::*;
use std::alloc::{Layout, alloc, dealloc};
use std::collections::BTreeMap;
use std::slice;

const PAGE: usize = PAGE_SIZE;

struct Mapping {
    layout: Layout,
    pointer: *mut u8,
    len: usize,
}

/// An in-memory mapping world: real page-aligned allocations with a logical length,
/// so the exact copy and unmap order of [`remap`] is exercised on the host.
struct Fake {
    maps: BTreeMap<usize, Mapping>,
    fixed_hint: Option<usize>,
}

impl Fake {
    fn new() -> Self {
        Self {
            maps: BTreeMap::new(),
            fixed_hint: None,
        }
    }

    fn is_free(&self, address: usize, len: usize) -> bool {
        let Some(end) = address.checked_add(len) else {
            return false;
        };
        for (start, mapping) in &self.maps {
            let Some(map_end) = start.checked_add(mapping.len) else {
                return false;
            };
            if address < map_end && *start < end {
                return false;
            }
        }
        true
    }

    /// Allocate real memory and record it under `key`; returns the real pointer.
    fn allocate_at(&mut self, key: usize, len: usize) -> usize {
        let layout = Layout::from_size_align(len, PAGE).expect("layout");
        // SAFETY: `len` is nonzero and the layout is valid.
        let pointer = unsafe { alloc(layout) };
        assert!(!pointer.is_null(), "allocation");
        self.maps.insert(
            key,
            Mapping {
                layout,
                pointer,
                len,
            },
        );
        pointer as usize
    }

    /// Allocate real memory and record it under its own address.
    fn allocate(&mut self, len: usize) -> usize {
        let layout = Layout::from_size_align(len, PAGE).expect("layout");
        // SAFETY: `len` is nonzero and the layout is valid.
        let pointer = unsafe { alloc(layout) };
        assert!(!pointer.is_null(), "allocation");
        let address = pointer as usize;
        self.maps.insert(
            address,
            Mapping {
                layout,
                pointer,
                len,
            },
        );
        address
    }

    /// Record a mapping at an address the test chooses; no copy may follow.
    fn map_at(&mut self, address: usize, len: usize) -> usize {
        assert!(self.is_free(address, len), "range already mapped");
        self.allocate_at(address, len);
        address
    }

    /// Allocate a mapping whose key is its real address, for the copy path.
    fn map_real(&mut self, len: usize) -> usize {
        self.allocate(len)
    }

    fn contains(&self, address: usize) -> bool {
        self.maps.contains_key(&address)
    }

    fn len(&self, address: usize) -> usize {
        self.maps.get(&address).expect("mapping").len
    }

    fn write(&mut self, address: usize, bytes: &[u8]) {
        let mapping = self.maps.get(&address).expect("mapping");
        assert!(bytes.len() <= mapping.len, "write past mapping");
        // SAFETY: the allocation is at least `len` bytes and `bytes` fits.
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), mapping.pointer, bytes.len()) };
    }
}

impl RemapOps for Fake {
    fn map(&mut self, hint: usize, len: usize, fixed: bool) -> Result<usize, Errno> {
        if fixed {
            if hint == 0 || !self.is_free(hint, len) {
                return Err(Errno::EEXIST);
            }
            self.fixed_hint = Some(hint);
            return Ok(self.allocate_at(hint, len));
        }
        if hint != 0 && self.is_free(hint, len) {
            // In-place growth is address-sensitive: report the exact hint and keep
            // the real allocation behind it for the later length checks.
            self.allocate_at(hint, len);
            return Ok(hint);
        }
        Ok(self.allocate(len))
    }

    fn unmap(&mut self, addr: usize, len: usize) -> Result<(), Errno> {
        let Some(end) = addr.checked_add(len) else {
            return Err(Errno::EINVAL);
        };
        let Some((&start, mapping)) = self
            .maps
            .iter()
            .find(|(start, mapping)| **start <= addr && end <= **start + mapping.len)
        else {
            return Err(Errno::EINVAL);
        };
        let map_end = start.checked_add(mapping.len).ok_or(Errno::EINVAL)?;
        if addr == start && end == map_end {
            let mapping = self.maps.remove(&start).expect("mapping");
            // SAFETY: the layout and pointer came from `alloc` and are removed here.
            unsafe { dealloc(mapping.pointer, mapping.layout) };
            return Ok(());
        }
        if addr > start && end == map_end {
            let entry = self.maps.get_mut(&start).expect("mapping");
            entry.len = addr.checked_sub(start).ok_or(Errno::EINVAL)?;
            return Ok(());
        }
        Err(Errno::EINVAL)
    }
}

fn moved(fake: &mut Fake) -> (usize, usize) {
    let old = fake.map_real(2 * PAGE);
    fake.write(old, b"hello");
    let new = remap(fake, old, 2 * PAGE, 3 * PAGE, mman::MREMAP_MAYMOVE, 0).expect("mremap");
    (old, new)
}

#[test]
fn a_move_copies_the_old_prefix_and_unmaps_the_old_range() {
    let mut fake = Fake::new();
    let (old, new) = moved(&mut fake);
    assert_ne!(new, old);
    assert!(!fake.contains(old));
    assert_eq!(fake.len(new), 3 * PAGE);
    // SAFETY: the mapping holds a full page and five bytes are readable.
    let bytes = unsafe { slice::from_raw_parts(fake.maps[&new].pointer, 5) };
    assert_eq!(bytes, b"hello");
}

#[test]
fn an_unchanged_range_is_returned_without_a_mapping_call() {
    let mut fake = Fake::new();
    let old = fake.map_at(0x2000_0000, PAGE);
    let got = remap(&mut fake, old, PAGE, PAGE, 0, 0).expect("mremap");
    assert_eq!(got, old);
    assert_eq!(fake.len(old), PAGE);
}

#[test]
fn a_shrunken_range_stays_and_releases_the_tail() {
    let mut fake = Fake::new();
    let old = fake.map_at(0x2000_0000, 2 * PAGE);
    fake.write(old, b"tail");
    let got = remap(&mut fake, old, 2 * PAGE, PAGE, 0, 0).expect("mremap");
    assert_eq!(got, old);
    assert_eq!(fake.len(old), PAGE);
}

#[test]
fn a_grow_without_maymove_extends_in_place_when_the_next_page_is_free() {
    let mut fake = Fake::new();
    let old = fake.map_at(0x2000_0000, PAGE);
    let got = remap(&mut fake, old, PAGE, 2 * PAGE, 0, 0).expect("mremap");
    assert_eq!(got, old);
    assert_eq!(fake.len(old), PAGE);
    assert!(fake.contains(old + PAGE));
}

#[test]
fn a_grow_without_maymove_is_enomem_when_the_next_page_is_busy() {
    let mut fake = Fake::new();
    let old = fake.map_at(0x2000_0000, PAGE);
    fake.map_at(old + PAGE, PAGE);
    let error = remap(&mut fake, old, PAGE, 2 * PAGE, 0, 0).expect_err("busy grow");
    assert_eq!(error, Errno::ENOMEM);
    assert_eq!(fake.len(old), PAGE);
}

#[test]
fn a_fixed_move_uses_the_requested_address() {
    let mut fake = Fake::new();
    let old = fake.map_real(PAGE);
    fake.write(old, b"fixed");
    let target = 0x3000_0000;
    let got = remap(
        &mut fake,
        old,
        PAGE,
        2 * PAGE,
        mman::MREMAP_MAYMOVE | mman::MREMAP_FIXED,
        target,
    )
    .expect("mremap");
    assert_ne!(got, 0);
    assert_eq!(fake.fixed_hint, Some(target));
    assert!(!fake.contains(old));
    assert_eq!(fake.len(target), 2 * PAGE);
    // SAFETY: the fixed mapping holds five written bytes.
    let bytes = unsafe { slice::from_raw_parts(fake.maps[&target].pointer, 5) };
    assert_eq!(bytes, b"fixed");
}

#[test]
fn a_fixed_move_over_the_source_is_einval() {
    let mut fake = Fake::new();
    let old = fake.map_real(2 * PAGE);
    let error = remap(
        &mut fake,
        old,
        2 * PAGE,
        PAGE,
        mman::MREMAP_MAYMOVE | mman::MREMAP_FIXED,
        old + PAGE,
    )
    .expect_err("overlap");
    assert_eq!(error, Errno::EINVAL);
    assert_eq!(fake.len(old), 2 * PAGE);
}

#[test]
fn invalid_arguments_are_rejected_before_any_mapping_call() {
    let mut fake = Fake::new();
    let old = fake.map_at(0x2000_0000, PAGE);
    assert_eq!(
        remap(&mut fake, old, PAGE, 0, 0, 0).expect_err("zero new size"),
        Errno::EINVAL
    );
    assert_eq!(
        remap(&mut fake, old, 0, PAGE, 0, 0).expect_err("zero old size"),
        Errno::EINVAL
    );
    assert_eq!(
        remap(&mut fake, old + 1, PAGE, PAGE, 0, 0).expect_err("unaligned"),
        Errno::EINVAL
    );
    assert_eq!(
        remap(&mut fake, old, PAGE, PAGE, mman::MREMAP_FIXED, 0).expect_err("fixed alone"),
        Errno::EINVAL
    );
    assert_eq!(
        remap(&mut fake, old, PAGE, PAGE, 0x8, 0).expect_err("unknown flag"),
        Errno::EINVAL
    );
    assert_eq!(
        remap(
            &mut fake,
            old,
            PAGE,
            PAGE,
            mman::MREMAP_MAYMOVE | mman::MREMAP_DONTUNMAP,
            0
        )
        .expect_err("dontunmap"),
        Errno::EINVAL
    );
    assert_eq!(fake.len(old), PAGE);
}

#[test]
fn an_enormous_new_size_is_enomem() {
    let mut fake = Fake::new();
    let old = fake.map_at(0x2000_0000, PAGE);
    let error = remap(&mut fake, old, PAGE, isize::MAX as usize, 0, 0).expect_err("size");
    assert_eq!(error, Errno::ENOMEM);
}
