// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

extern crate std;

use super::{Errno, UserSlice};
use core::cell::RefCell;

#[path = "../../../kernel/src/syscall/observe_output.rs"]
mod output;

const BASE: u64 = 0x400000;

struct Memory {
    present: bool,
    error: Option<Errno>,
    prepared: Option<UserSlice>,
    copies: usize,
    data: [u8; 10],
}

std::thread_local! {
    static MEMORY: RefCell<Memory> = const { RefCell::new(Memory {
        present: false, error: None, prepared: None, copies: 0, data: [11; 10],
    }) };
}

mod usercopy {
    use super::*;

    pub(super) fn copy_to_user(dst: UserSlice, src: &[u8]) -> Result<(), Errno> {
        MEMORY.with_borrow_mut(|mem| {
            mem.copies += 1;
            if !mem.present {
                return Err(Errno::EFAULT);
            }
            assert_eq!(dst.length(), src.len() as u64);
            mem.data[1..9].copy_from_slice(src);
            Ok(())
        })
    }

    pub(super) fn copy_to_user_prepared(dst: UserSlice, src: &[u8]) -> Result<(), Errno> {
        MEMORY.with_borrow_mut(|mem| {
            assert!(mem.prepared.replace(dst).is_none());
            if let Some(error) = mem.error {
                return Err(error);
            }
            mem.present = true;
            Ok(())
        })?;
        copy_to_user(dst, src)
    }
}

#[test]
fn observe_copyout_prepares_untouched_data() {
    assert_eq!(output::write(BASE, b"snapshot"), Ok(()));
    MEMORY.with_borrow(|mem| {
        assert_eq!(mem.prepared, Some(UserSlice::new(BASE, 8).unwrap()));
        assert_eq!(mem.copies, 1);
        assert_eq!(&mem.data, b"\x0bsnapshot\x0b");
    });
}

#[test]
fn observe_copyout_resident_and_zero_fill() {
    for fill in [0, 11] {
        MEMORY.with_borrow_mut(|mem| {
            mem.present = true;
            mem.prepared = None;
            mem.data.fill(fill);
        });
        assert_eq!(output::write(BASE, b"snapshot"), Ok(()));
        MEMORY.with_borrow(|mem| assert_eq!(&mem.data[1..9], b"snapshot"));
    }
}

#[test]
fn observe_copyout_exact_range() {
    assert_eq!(output::write(u64::MAX, &[]), Ok(()));
    assert_eq!(output::write(u64::MAX, b"snapshot"), Err(Errno::EFAULT));
    MEMORY.with_borrow(|mem| assert!(mem.prepared.is_none() && mem.copies == 0));
    for (offset, pages) in [(4088, 1), (4092, 2)] {
        output::write(BASE + offset, b"snapshot").unwrap();
        MEMORY.with_borrow_mut(|mem| {
            let dst = mem.prepared.take().unwrap();
            assert_eq!(dst.address(), BASE + offset);
            let mut visits = 0;
            dst.visit_pages(|_| {
                visits += 1;
                Ok(())
            })
            .unwrap();
            assert_eq!(visits, pages);
        });
    }
}

#[test]
fn observe_copyout_stops_on_preparation_error() {
    for error in [Errno::EFAULT, Errno::EINTR] {
        MEMORY.with_borrow_mut(|mem| {
            mem.error = Some(error);
            mem.prepared = None;
        });
        assert_eq!(output::write(BASE, b"snapshot"), Err(error));
        MEMORY.with_borrow(|mem| {
            assert_eq!(mem.copies, 0);
            assert_eq!(mem.data, [11; 10]);
        });
    }
}
