// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the bounded inline page list.

use super::*;

fn page(value: u64) -> PhysAddr {
    PhysAddr(value * crate::PAGE_SIZE)
}

#[test]
fn a_short_capture_keeps_every_page_inline() {
    for pages in 1..=INLINE_PAGES {
        let mut list = PageList::with_capacity(pages);
        for index in 0..pages {
            list.push(page(index as u64 + 2));
        }
        assert!(!list.spilled(), "pages={pages} stays inline");
        assert_eq!(list.len(), pages);
        assert_eq!(list.as_slice().len(), pages);
        for index in 0..pages {
            assert_eq!(list.get(index), Some(page(index as u64 + 2)));
        }
        assert_eq!(list.get(pages), None);
    }
}

#[test]
fn a_larger_capture_spills_once_and_keeps_the_order() {
    let pages = INLINE_PAGES + 3;
    let mut list = PageList::with_capacity(pages);
    for index in 0..pages {
        list.push(page(index as u64 + 2));
    }
    assert!(list.spilled(), "a capture above the inline bound spills");
    assert_eq!(list.len(), pages);
    for index in 0..pages {
        assert_eq!(list.get(index), Some(page(index as u64 + 2)));
    }
    assert_eq!(list.as_slice().len(), pages);
}

#[test]
fn a_list_with_no_hint_spills_when_it_grows_past_the_bound() {
    let mut list = PageList::new();
    for index in 0..INLINE_PAGES {
        list.push(page(index as u64));
    }
    assert!(!list.spilled());
    list.push(page(INLINE_PAGES as u64));
    assert!(list.spilled());
    assert_eq!(list.len(), INLINE_PAGES + 1);
    assert_eq!(list.get(INLINE_PAGES), Some(page(INLINE_PAGES as u64)));
}

#[test]
fn clear_returns_the_list_to_its_inline_shape() {
    let mut list = PageList::with_capacity(INLINE_PAGES + 1);
    list.push(page(1));
    list.push(page(2));
    assert!(list.spilled());
    list.clear();
    assert!(list.is_empty());
    assert!(!list.spilled());
    assert_eq!(list.as_slice(), &[]);
}

#[test]
fn teardown_reuses_initialized_storage_including_aliases() {
    for pages in [0, 1, INLINE_PAGES, INLINE_PAGES + 1, 256] {
        let mut list = PageList::with_capacity(pages);
        for i in 0..pages {
            list.push(page((i / 2) as u64));
        }
        let base = list.as_slice().as_ptr();
        let frames = list.as_mut_slice();
        assert_eq!(frames.as_ptr(), base);
        assert_eq!(frames.len(), pages);
        frames.reverse();
        for i in 0..pages {
            assert_eq!(list.get(i), Some(page(((pages - 1 - i) / 2) as u64)));
        }
    }
}

#[test]
fn the_inline_metadata_stays_inside_the_s192_envelope() {
    // The archived S192 stack bound is about the process-create frame. The capture page lists
    // are heap-owned by the request, and both must remain a small fixed value.
    assert!(core::mem::size_of::<PageList>() <= 128);
    assert!(core::mem::size_of::<PageList>() * 2 <= 256);
}
