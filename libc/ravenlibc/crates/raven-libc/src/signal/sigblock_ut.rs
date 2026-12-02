// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

use core::cell::RefCell;

use raven_libc_abi::structs::Sigaction;

struct MockOps {
    result: c_int,
    old: u64,
    seen_how: RefCell<Option<c_int>>,
    seen: RefCell<Option<u64>>,
}

impl MockOps {
    fn new(result: c_int, old: u64) -> Self {
        Self {
            result,
            old,
            seen_how: RefCell::new(None),
            seen: RefCell::new(None),
        }
    }
}

impl SignalOps for MockOps {
    fn sigaction(&self, _signo: c_int, _new: *const Sigaction, _old: *mut Sigaction) -> c_int {
        0
    }

    fn sigprocmask(&self, how: c_int, set: *const SigSet, old: *mut SigSet) -> c_int {
        *self.seen_how.borrow_mut() = Some(how);
        if !set.is_null() {
            *self.seen.borrow_mut() = Some(unsafe { (*set).0[0] });
        }
        if !old.is_null() {
            let mut value = SigSet::empty();
            value.0[0] = self.old;
            unsafe { *old = value };
        }
        self.result
    }
}

#[test]
fn sigblock_blocks_and_returns_the_previous_mask() {
    let ops = MockOps::new(0, 0x5a);
    assert_eq!(sigblock_from(&ops, 0x33), 0x5a);
    assert_eq!(*ops.seen.borrow(), Some(0x33));
    assert_eq!(*ops.seen_how.borrow(), Some(SIG_BLOCK));
}

#[test]
fn sigblock_returns_the_error() {
    let ops = MockOps::new(-1, 0);
    assert_eq!(sigblock_from(&ops, 0x33), -1);
}

#[test]
fn sigblock_preserves_all_32_bits() {
    let ops = MockOps::new(0, 0);
    assert_eq!(sigblock_from(&ops, -1), 0);
    assert_eq!(*ops.seen.borrow(), Some(0xffff_ffff));
}
