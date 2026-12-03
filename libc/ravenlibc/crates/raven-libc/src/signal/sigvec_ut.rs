// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;

struct MockOps {
    action_result: c_int,
    old_action: Sigaction,
    mask_result: c_int,
    old_mask: u64,
    seen_action: RefCell<Option<Sigaction>>,
    seen_mask: RefCell<Option<u64>>,
}

impl MockOps {
    fn new() -> Self {
        Self {
            action_result: 0,
            old_action: Sigaction::ZERO,
            mask_result: 0,
            old_mask: 0,
            seen_action: RefCell::new(None),
            seen_mask: RefCell::new(None),
        }
    }
}

impl SignalOps for MockOps {
    fn sigaction(&self, _signo: c_int, new: *const Sigaction, old: *mut Sigaction) -> c_int {
        if !new.is_null() {
            *self.seen_action.borrow_mut() = Some(unsafe { *new });
        }
        if !old.is_null() {
            unsafe { *old = self.old_action };
        }
        self.action_result
    }

    fn sigprocmask(&self, _how: c_int, set: *const SigSet, old: *mut SigSet) -> c_int {
        if !set.is_null() {
            *self.seen_mask.borrow_mut() = Some(unsafe { (*set).0[0] });
        }
        if !old.is_null() {
            let mut value = SigSet::empty();
            value.0[0] = self.old_mask;
            unsafe { *old = value };
        }
        self.mask_result
    }
}

fn handler(value: usize) -> *mut c_void {
    ptr::without_provenance_mut(value)
}

fn sig_ign() -> *mut c_void {
    handler(1)
}

fn old_action() -> Sigaction {
    let mut mask = SigsetT::ZERO;
    mask.bytes[0] = 2;
    Sigaction {
        sa_handler: sig_ign(),
        sa_mask: mask,
        sa_flags: SA_RESTART,
        sa_restorer: ptr::null_mut(),
    }
}

fn zero_sv() -> SigVec {
    SigVec {
        sv_handler: ptr::null_mut(),
        sv_mask: 0,
        sv_flags: 0,
    }
}

#[test]
fn sigvec_maps_handler_mask_and_flags() {
    let mut ops = MockOps::new();
    ops.old_action = old_action();
    let sv = SigVec {
        sv_handler: handler(0x1234),
        sv_mask: 5,
        sv_flags: 0,
    };
    let mut osv = zero_sv();
    assert_eq!(unsafe { sigvec_from(&ops, 10, &sv, &mut osv) }, 0);
    let seen = ops.seen_action.borrow().unwrap();
    assert_eq!(seen.sa_handler, handler(0x1234));
    assert_eq!(seen.sa_mask.bytes[0], 5);
    assert_eq!(seen.sa_flags, SA_RESTART);
    assert_eq!(osv.sv_handler, sig_ign());
    assert_eq!(osv.sv_mask, 2);
    assert_eq!(osv.sv_flags, 0);
}

#[test]
fn sigvec_sig_dfl_and_sig_ign_are_preserved() {
    for handler in [ptr::null_mut(), sig_ign()] {
        let ops = MockOps::new();
        let sv = SigVec {
            sv_handler: handler,
            sv_mask: 0,
            sv_flags: SA_RESTART,
        };
        let mut osv = zero_sv();
        assert_eq!(unsafe { sigvec_from(&ops, 2, &sv, &mut osv) }, 0);
        let seen = ops.seen_action.borrow().unwrap();
        assert_eq!(seen.sa_handler, handler);
        assert_eq!(seen.sa_flags, 0);
    }
}

#[test]
fn sigvec_null_sv_is_a_query() {
    let ops = MockOps::new();
    let mut osv = zero_sv();
    assert_eq!(unsafe { sigvec_from(&ops, 2, ptr::null(), &mut osv) }, 0);
    assert!(ops.seen_action.borrow().is_none());
    assert!(osv.sv_handler.is_null());
}

#[test]
fn sigvec_invalid_signal_returns_error_without_old() {
    let mut ops = MockOps::new();
    ops.action_result = -1;
    let mut osv = SigVec {
        sv_handler: handler(0xdead),
        sv_mask: 7,
        sv_flags: 9,
    };
    assert_eq!(unsafe { sigvec_from(&ops, 0, ptr::null(), &mut osv) }, -1);
    assert_eq!(osv.sv_handler, handler(0xdead));
    assert_eq!(osv.sv_mask, 7);
    assert_eq!(osv.sv_flags, 9);
}

#[test]
fn sigvec_flag_without_interrupt_gets_it_in_the_old_field() {
    let ops = MockOps::new();
    let sv = SigVec {
        sv_handler: ptr::null_mut(),
        sv_mask: 0,
        sv_flags: SA_RESTART,
    };
    let mut osv = zero_sv();
    assert_eq!(unsafe { sigvec_from(&ops, 3, &sv, &mut osv) }, 0);
    assert_eq!(osv.sv_flags, SA_RESTART);
}
