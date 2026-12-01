// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Host tests for the `mremap` decision and tail release.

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

/// An in-memory mapping world with real page-aligned allocations and a logical
/// length, so the exact tail release of [`remap`] is exercised on the host.
struct Fake {
    maps: BTreeMap<usize, Mapping>,
    unmaps: Vec<(usize, usize)>,
}

impl Fake {
    fn new() -> Self {
        Self {
            maps: BTreeMap::new(),
            unmaps: Vec::new(),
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

    fn map_at(&mut self, address: usize, len: usize) -> usize {
        assert!(self.is_free(address, len), "range already mapped");
        let layout = Layout::from_size_align(len, PAGE).expect("layout");
        // SAFETY: `len` is nonzero and the layout is valid.
        let pointer = unsafe { alloc(layout) };
        assert!(!pointer.is_null(), "allocation");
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

    fn read(&self, address: usize, len: usize) -> &[u8] {
        let mapping = self.maps.get(&address).expect("mapping");
        assert!(len <= mapping.len, "read past mapping");
        // SAFETY: the allocation is at least `len` bytes.
        unsafe { slice::from_raw_parts(mapping.pointer, len) }
    }
}

impl RemapOps for Fake {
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
            self.unmaps.push((addr, len));
            return Ok(());
        }
        if addr > start && end == map_end {
            let entry = self.maps.get_mut(&start).expect("mapping");
            entry.len = addr.checked_sub(start).ok_or(Errno::EINVAL)?;
            self.unmaps.push((addr, len));
            return Ok(());
        }
        Err(Errno::EINVAL)
    }
}

#[test]
fn an_unchanged_range_is_returned_without_an_unmap() {
    let mut fake = Fake::new();
    let old = fake.map_at(0x2000_0000, PAGE);
    let got = remap(&mut fake, old, PAGE, PAGE, 0, 0).expect("mremap");
    assert_eq!(got, old);
    assert_eq!(fake.len(old), PAGE);
    assert!(fake.unmaps.is_empty());
}

#[test]
fn a_shrunken_range_stays_and_releases_the_tail() {
    let mut fake = Fake::new();
    let old = fake.map_at(0x2000_0000, 2 * PAGE);
    fake.write(old, b"tail");
    let got = remap(&mut fake, old, 2 * PAGE, PAGE, 0, 0).expect("mremap");
    assert_eq!(got, old);
    assert_eq!(fake.len(old), PAGE);
    assert_eq!(fake.unmaps, alloc::vec![(old + PAGE, PAGE)]);
    assert_eq!(fake.read(old, 4), b"tail");
}

#[test]
fn a_grow_without_maymove_is_enomem_and_leaves_the_mapping_alone() {
    let mut fake = Fake::new();
    let old = fake.map_at(0x2000_0000, PAGE);
    fake.write(old, b"keep");
    let error = remap(&mut fake, old, PAGE, 2 * PAGE, 0, 0).expect_err("grow");
    assert_eq!(error, Errno::ENOMEM);
    assert_eq!(fake.len(old), PAGE);
    assert!(fake.unmaps.is_empty());
    assert_eq!(fake.read(old, 4), b"keep");
}

#[test]
fn a_maymove_grow_is_enomem_and_leaves_the_mapping_alone() {
    let mut fake = Fake::new();
    let old = fake.map_at(0x2000_0000, 2 * PAGE);
    fake.write(old, b"shared");
    let error =
        remap(&mut fake, old, 2 * PAGE, 3 * PAGE, mman::MREMAP_MAYMOVE, 0).expect_err("move");
    assert_eq!(error, Errno::ENOMEM);
    assert_eq!(fake.len(old), 2 * PAGE);
    assert!(fake.unmaps.is_empty());
    assert_eq!(fake.read(old, 6), b"shared");
}

#[test]
fn a_fixed_move_is_enomem_and_leaves_the_mapping_alone() {
    let mut fake = Fake::new();
    let old = fake.map_at(0x2000_0000, PAGE);
    let error = remap(
        &mut fake,
        old,
        PAGE,
        2 * PAGE,
        mman::MREMAP_MAYMOVE | mman::MREMAP_FIXED,
        0x3000_0000,
    )
    .expect_err("fixed");
    assert_eq!(error, Errno::ENOMEM);
    assert!(fake.contains(old));
    assert!(!fake.contains(0x3000_0000));
    assert!(fake.unmaps.is_empty());
}

#[test]
fn invalid_arguments_are_rejected_before_any_unmap() {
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
    assert!(fake.unmaps.is_empty());
}

#[test]
fn an_enormous_new_size_is_enomem() {
    let mut fake = Fake::new();
    let old = fake.map_at(0x2000_0000, PAGE);
    let error = remap(&mut fake, old, PAGE, isize::MAX as usize, 0, 0).expect_err("size");
    assert_eq!(error, Errno::ENOMEM);
}
