// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the capture-slot page allocator.

use super::*;

#[test]
fn two_captures_share_one_slot_without_overlapping_pages() {
    let mut slots = CaptureSlots::new();
    let request = slots.acquire(1).expect("request range");
    let reply = slots.acquire(1).expect("reply range");
    assert_eq!(request.slot, reply.slot);
    assert_ne!(request.page, reply.page);
    let stats = slots.stats();
    assert_eq!(stats.captures, 2);
    assert_eq!(stats.pages, 2);
}

#[test]
fn a_slot_exhausts_by_pages_then_the_next_slot_is_used() {
    let mut slots = CaptureSlots::new();
    let first = slots.acquire(SLOT_PAGES as u64).expect("whole first slot");
    let second = slots.acquire(SLOT_PAGES as u64).expect("whole second slot");
    assert_ne!(first.slot, second.slot);
    assert_eq!(slots.stats().pages, SLOT_PAGES * 2);
}

#[test]
fn oversized_capture_is_rejected_without_taking_pages() {
    let mut slots = CaptureSlots::new();
    assert!(slots.acquire(SLOT_PAGES as u64 + 1).is_none());
    assert_eq!(slots.stats().pages, 0);
}

#[test]
fn release_returns_the_range_to_the_pool() {
    let mut slots = CaptureSlots::new();
    let range = slots.acquire(2).expect("range");
    slots.release(range);
    assert_eq!(slots.stats().captures, 0);
    assert_eq!(slots.acquire(2), Some(range));
}

#[test]
fn double_release_is_idempotent() {
    let mut slots = CaptureSlots::new();
    let range = slots.acquire(1).expect("range");
    slots.release(range);
    slots.release(range);
    assert_eq!(slots.stats().captures, 0);
    assert_eq!(slots.acquire(1), Some(range));
}

#[test]
fn peak_tracks_captures_and_pages() {
    let mut slots = CaptureSlots::new();
    let first = slots.acquire(2).expect("first");
    let second = slots.acquire(3).expect("second");
    slots.release(first);
    let stats = slots.stats();
    assert_eq!(stats.captures, 1);
    assert_eq!(stats.capture_peak, 2);
    assert_eq!(stats.pages, 3);
    assert_eq!(stats.page_peak, 5);
    slots.release(second);
    assert_eq!(slots.stats().captures, 0);
}

#[test]
fn unrelated_mapping_keeps_root_and_copy_back_per_page() {
    let captured_root = 0x1000;
    let captured_frame = 0x7000;
    // Another thread's MAP/UNMAP changes the mapping generation but not the page-table root.
    assert!(address_space_matches(captured_root, Some(captured_root)));
    // The captured page still translates to the same writable frame, so copy-back proceeds.
    assert!(page_copy_allowed(
        captured_frame,
        Some(captured_frame),
        true
    ));
}

#[test]
fn replaced_capture_mapping_is_skipped() {
    let captured_frame = 0x7000;
    let replacement = 0x8000;
    assert!(!page_copy_allowed(captured_frame, Some(replacement), true));
    assert!(!page_copy_allowed(captured_frame, None, true));
    assert!(!page_copy_allowed(
        captured_frame,
        Some(captured_frame),
        false
    ));
}

#[test]
fn process_exit_and_exec_drop_copy_back() {
    let captured_root = 0x1000;
    assert!(!address_space_matches(captured_root, None));
    assert!(!address_space_matches(captured_root, Some(0x2000)));
}

#[test]
fn copy_back_window_covers_only_the_requested_bytes() {
    // A 64-byte FSTAT record at offset 0x1e0 in the first page moves only those bytes; the rest
    // of the page (including the caller's frame header above the buffer) is left untouched.
    assert_eq!(copy_window(0, 0x1e0, 64), Some((0x1e0, 64)));
    assert_eq!(copy_window(1, 0x1e0, 64), None);
    // A window that crosses a page boundary is split at the boundary.
    assert_eq!(copy_window(0, 0xff0, 0x20), Some((0xff0, 0x10)));
    assert_eq!(copy_window(1, 0xff0, 0x20), Some((0, 0x10)));
    // A whole page followed by a partial tail.
    assert_eq!(copy_window(0, 0, 0x1800), Some((0, 0x1000)));
    assert_eq!(copy_window(1, 0, 0x1800), Some((0, 0x800)));
    assert_eq!(copy_window(2, 0, 0x1800), None);
}

#[test]
fn every_requested_range_copies_exactly_its_bytes() {
    // The ticket's boundary matrix: unaligned starts 0/1/63/4095 and lengths
    // 1/63/4095/4096/4097. The per-page windows must partition the request
    // exactly: every requested byte appears once, and no byte outside it
    // appears at all.
    for offset in [0u64, 1, 63, 4095] {
        for len in [1u64, 63, 4095, 4096, 4097] {
            let pages = (offset + len).div_ceil(PAGE);
            let mut total = 0usize;
            for page in 0..pages {
                let (skip, count) = copy_window(page, offset, len).expect("requested page");
                assert!(
                    skip < PAGE as usize,
                    "offset={offset} len={len} page={page}"
                );
                assert!(count > 0, "offset={offset} len={len} page={page}");
                assert!(
                    skip + count <= PAGE as usize,
                    "offset={offset} len={len} page={page}"
                );
                if page == 0 {
                    assert_eq!(skip as u64, offset);
                }
                total += count;
            }
            assert_eq!(total as u64, len, "offset={offset} len={len}");
            assert!(
                copy_window(pages, offset, len).is_none(),
                "offset={offset} len={len} past the request"
            );
        }
    }
}

#[test]
fn copy_back_follows_status_and_validated_length() {
    // FreeBSD copyout writes only the residual the syscall produced; a zero-length,
    // short or failed result never writes the requested tail.
    assert_eq!(copyback_len(0, 0, 4096), 0);
    assert_eq!(copyback_len(0, 1, 4096), 1);
    assert_eq!(copyback_len(0, 63, 4096), 63);
    assert_eq!(copyback_len(0, 4096, 4096), 4096);
    // A result beyond the requested window is a protocol violation: fail closed,
    // do not write an arbitrary prefix.
    assert_eq!(copyback_len(0, 4097, 4096), 0);
    // An error reply carries its reported length for diagnostics but delivers no bytes.
    assert_eq!(copyback_len(i32::from(Errno::EIO.0), 4096, 4096), 0);
}

#[test]
fn direction_selects_the_transfer() {
    assert!(Direction::Input.copies_in());
    assert!(!Direction::Input.copies_back());
    assert!(!Direction::Output.copies_in());
    assert!(Direction::Output.copies_back());
    assert!(Direction::InOut.copies_in());
    assert!(Direction::InOut.copies_back());
}

#[test]
fn a_page_hold_defers_the_free_to_the_last_unpin() {
    use crate::memory::uspace::CapturePins;

    // A page held across a request is freed when its mapping leaves, but only by the
    // last unpin: this is the vm_page_hold/vm_page_unhold rule.
    let mut pins = CapturePins::default();
    pins.pin(0x1000);
    assert!(pins.defer_free(0x1000));
    assert_eq!(pins.unpin(0x1000), Some(0x1000));
    assert!(!pins.defer_free(0x4000));

    // Two captures over the same frame keep it until both release it.
    let mut pins = CapturePins::default();
    pins.pin(0x2000);
    pins.pin(0x2000);
    assert!(pins.defer_free(0x2000));
    assert_eq!(pins.unpin(0x2000), None);
    assert_eq!(pins.unpin(0x2000), Some(0x2000));

    // A frame that is still mapped is not freed by an unpin.
    let mut pins = CapturePins::default();
    pins.pin(0x3000);
    assert_eq!(pins.unpin(0x3000), None);
}
