// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Fail each index allocation and retry the exact same grant and transaction.

use raven_pager::backing::{FileKey, ProviderId};
use raven_pager::file_backing_ctl::{
    BEGIN_WRITE, BackingCtl, CtlError, FINISH_ABORT, GRANT_PRIVATE,
};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static ORDINAL: Cell<usize> = const { Cell::new(0) };
}
struct Fail;
#[global_allocator]
static ALLOCATOR: Fail = Fail;

// SAFETY: successful operations delegate unchanged to the same system allocator.
unsafe impl GlobalAlloc for Fail {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ORDINAL.with(|n| n.replace(n.get().saturating_sub(1))) == 1 {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller provided a non-zero valid layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: each allocation came from System with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[test]
fn failed_first_grant_leaves_no_key_or_lease() {
    let key = FileKey::new(ProviderId::new(9).unwrap(), 11, 5).unwrap();
    for allocation in 1..=2 {
        let mut table = BackingCtl::new(9).unwrap();
        ORDINAL.with(|n| n.set(allocation));
        let failed = table.grant(key, GRANT_PRIVATE, 4096, 0, 4096, 1);
        ORDINAL.with(|n| n.set(0));
        assert_eq!(failed, Err(CtlError::NoMemory));
        assert!(table.is_empty());
        let (id, seq, lease) = table.grant(key, GRANT_PRIVATE, 4096, 0, 4096, 1).unwrap();
        assert_eq!((id, seq, lease.get()), (1, 1, 1));
        ORDINAL.with(|n| n.set(1));
        let failed = table.begin(id, BEGIN_WRITE, seq, 0, 1, 1);
        ORDINAL.with(|n| n.set(0));
        assert_eq!(failed, Err(CtlError::NoMemory));
        let token = table.begin(id, BEGIN_WRITE, seq, 0, 1, 1).unwrap();
        assert_eq!(token, 1);
        assert_eq!(table.finish(token, FINISH_ABORT, 4096, 0), Ok(seq));
        table.close(id).unwrap();
        table.release(id, lease).unwrap();
        assert!(table.is_empty());
    }
}
