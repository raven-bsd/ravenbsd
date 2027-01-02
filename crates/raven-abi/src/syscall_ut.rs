// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the raw constants and extended thread-create payload.

use super::*;
use crate::types::Handle;

#[test]
fn numbers_are_unique_and_roundtrip() {
    for (i, a) in Syscall::ALL.iter().enumerate() {
        assert_eq!(Syscall::from_usize(*a as usize), Some(*a));
        for b in &Syscall::ALL[i + 1..] {
            assert_ne!(*a as usize, *b as usize, "{a:?} and {b:?} share a number");
        }
    }
}

#[test]
fn vfs_open_selectors_do_not_shadow_the_existing_native_pipe_abi() {
    // PIPE/PIPE2 predate the R05 extension and are used by libc, raven-rt and raw callers.
    for selector in [OPEN_NODE, OPEN_BYTES] {
        assert_ne!(selector, 0x6e, "VFS selector shadows PIPE");
        assert_ne!(selector, 0x6f, "VFS selector shadows PIPE2");
        assert!(!Syscall::ALL.iter().any(|call| *call as usize == selector));
    }
    assert_ne!(OPEN_NODE, OPEN_BYTES);
    for selector in [OPEN_NODE, OPEN_BYTES] {
        assert!(![VFS_PATH_CTL, 0x101, 0x103].contains(&selector));
    }
}

#[test]
fn unknown_numbers_are_none() {
    assert_eq!(Syscall::from_usize(0), None);
    assert_eq!(Syscall::from_usize(0xdead), None);
}

#[test]
fn m1_numbers_are_frozen() {
    assert_eq!(Syscall::EXIT as usize, 0x01);
    assert_eq!(Syscall::DEBUG_WRITE as usize, 0x03);
    assert_eq!(Syscall::UNAME as usize, 0x06);
    assert_eq!(Syscall::FUTEX as usize, 0x22);
    assert_eq!(Syscall::PROC_CREATE as usize, 0x30);
    assert_eq!(Syscall::PROC_WAIT as usize, 0x31);
    assert_eq!(Syscall::MAP as usize, 0x40);
    assert_eq!(Syscall::MEMOBJ_CREATE as usize, 0x43);
    assert_eq!(Syscall::HANDLE_DUP as usize, 0x51);
}

#[test]
fn handle_none_is_all_ones() {
    assert_eq!(Handle::NONE.0, u32::MAX);
}

#[test]
fn thread_extensions_are_frozen() {
    assert_eq!(THREAD_SELF, 0x24);
    assert_eq!(THREAD_EXIT_EX, 0x25);
    assert_eq!(ROBUST_LIST_SET, 0x26);
    assert_eq!(HANDLE_COPY, 0x54);
    assert_eq!(HANDLE_TRANSFER_FILE, 0x55);
    assert_eq!(THREAD_CREATE_EX, 1);
    assert_eq!(core::mem::size_of::<ThreadCreateEx>(), 24);
    let extended = ThreadCreateEx {
        tp: 0x1000,
        tid_out: 0x2000,
        clear_tid_addr: 0x3000,
    };
    assert_eq!(extended.tp, 0x1000);
    assert_eq!(extended.tid_out, 0x2000);
    assert_eq!(extended.clear_tid_addr, 0x3000);
}

#[test]
fn signal_syscalls_are_frozen() {
    assert_eq!(THREAD_KICK, 0x81);
    assert_eq!(PROC_SIGRECV_EX, 0x85);
    assert_eq!(PROC_SIGQUEUE, 0x86);
    assert_eq!(PROC_SIGRECV_DELIVERABLE, 2);
}

#[test]
fn wait6_raw_seam_is_frozen() {
    // Contract C21: the raw `PROC_WAIT6` number and the six-argument FreeBSD order.
    assert_eq!(PROC_WAIT6, 0x8E);
}

#[test]
fn user_copy_raw_seam_is_frozen_and_does_not_alias_wait6() {
    // S173b: the fault-safe poll snapshot needs its own raw number; `0x8E` is PROC_WAIT6.
    assert_eq!(USER_COPY, 0x8F);
    assert_ne!(USER_COPY, PROC_WAIT6);
}

#[test]
fn sysinfo_raw_seam_does_not_alias_clock_set() {
    // PG-21's sketch named 0x09, which S72 assigned to CLOCK_SET; SYSINFO uses the next free
    // basic number and must never shadow the clock write.
    assert_eq!(SYSINFO, 0x0A);
    assert_ne!(SYSINFO, 0x09);
    assert_eq!(CLOCK_ADJUST, 0x10);
    assert_ne!(CLOCK_ADJUST, SYSINFO);
    assert_ne!(CLOCK_ADJUST, 0x09);
}

#[test]
fn dma_sync_raw_seam_is_frozen_and_not_a_variant() {
    // Contract C22: DMA_SYNC is the next free driver number after IRQ_ACK and stays a raw
    // seam so every existing exhaustive `Syscall` match compiles unchanged.
    assert_eq!(DMA_SYNC, 0x77);
    assert_eq!(Syscall::IRQ_ACK as usize, 0x76);
    assert_eq!(Syscall::from_usize(DMA_SYNC), None);
    assert!(!Syscall::ALL.iter().any(|call| *call as usize == DMA_SYNC));
}

#[test]
fn dma_sync_operations_are_distinct_and_frozen() {
    // Contract C22: one operation value per direction; a driver must never guess a bitmask.
    assert_eq!(DMA_SYNC_TO_DEVICE, 1);
    assert_eq!(DMA_SYNC_FROM_DEVICE, 2);
    assert_eq!(DMA_SYNC_BIDIRECTIONAL, 3);
    assert_ne!(DMA_SYNC_TO_DEVICE, DMA_SYNC_FROM_DEVICE);
    assert_ne!(DMA_SYNC_TO_DEVICE, DMA_SYNC_BIDIRECTIONAL);
    assert_ne!(DMA_SYNC_FROM_DEVICE, DMA_SYNC_BIDIRECTIONAL);
}

#[test]
fn dma_allocation_flags_are_disjoint_and_masked() {
    // Contract C22: the two allocation flags are independent bits and the mask is exactly
    // those bits so the kernel never rejects a defined flag as unknown.
    assert_eq!(DMA_FLAG_NON_CACHEABLE, 1);
    assert_eq!(DMA_FLAG_REQUIRE_ISOLATED, 2);
    assert_eq!(DMA_FLAG_NON_CACHEABLE & DMA_FLAG_REQUIRE_ISOLATED, 0);
    assert_eq!(
        DMA_FLAGS_MASK,
        DMA_FLAG_NON_CACHEABLE | DMA_FLAG_REQUIRE_ISOLATED
    );
    assert_eq!(
        DMA_FLAGS_MASK & !(DMA_FLAG_NON_CACHEABLE | DMA_FLAG_REQUIRE_ISOLATED),
        0
    );
}

#[test]
fn dma_info_reports_one_isolation_class_and_the_sync_bit() {
    // Contract C22: the isolation classes are mutually exclusive bits; reporting two at once is
    // a kernel contract violation, not an extra capability.
    assert_eq!(DMA_INFO_UNPROTECTED, 1);
    assert_eq!(DMA_INFO_ISOLATED, 2);
    assert_eq!(DMA_INFO_WINDOW, 4);
    assert_eq!(DMA_INFO_SYNC_REQUIRED, 8);
    assert_eq!(DMA_INFO_ISOLATION_MASK, 7);
    for first in [DMA_INFO_UNPROTECTED, DMA_INFO_ISOLATED, DMA_INFO_WINDOW] {
        for second in [DMA_INFO_UNPROTECTED, DMA_INFO_ISOLATED, DMA_INFO_WINDOW] {
            if first != second {
                assert_eq!(first & second, 0);
            }
        }
    }
    assert_eq!(DMA_INFO_SYNC_REQUIRED & DMA_INFO_ISOLATION_MASK, 0);
}
