// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Fail each individual argv, script, cwd and descriptor snapshot allocation.

use raven_libc_platform::{Errno, FakeSys, Platform};
use raven_libc_proc::exec_path::{script_argv, try_strings};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static ORDINAL: Cell<usize> = const { Cell::new(0) };
}
struct Fail;
#[global_allocator]
static ALLOCATOR: Fail = Fail;

// SAFETY: all successful allocations and matching frees use System unchanged.
unsafe impl GlobalAlloc for Fail {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ORDINAL.with(|n| n.replace(n.get().saturating_sub(1))) == 1 {
            return std::ptr::null_mut();
        }
        // SAFETY: the allocator caller supplied a valid layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: System owns every successful allocation.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[test]
fn each_refusal_unwinds_before_submission_and_retry_succeeds() {
    let fake = FakeSys::new();
    fake.dir(b"/");
    fake.file(b"/a", b"x");
    let platform = Platform::new(fake);
    let first = platform.open(b"/a", 0, 0).unwrap();
    let keep = platform.dup(first, 0, false).unwrap();
    platform.set_cloexec(first, true).unwrap();
    let other = platform.open(b"/a", 0, 0).unwrap();
    platform.set_cloexec(other, true).unwrap();
    let other_handle = platform.get(other).unwrap().handle().0;
    let initial = || {
        (
            platform.backend().open_handles(),
            platform.open_count(),
            platform.ofd_refs(),
        )
    };
    let baseline = initial();
    let args = [b"a".to_vec(), b"b".to_vec()];
    let submissions = Cell::new(0);
    let attempt = || {
        let _cwd = platform.try_cwd()?;
        let copy = try_strings(&args).map_err(|_| Errno::ENOMEM)?;
        let _script = script_argv(&copy, b"/a").map_err(|_| Errno::ENOMEM)?;
        platform.with_exec_fds(
            None,
            || Ok(()),
            |env, close, unlock| {
                submissions.set(submissions.get() + 1);
                !env.is_empty() && close == [other_handle] && unlock.len() == 2
            },
        )
    };
    for ordinal in 1..=64 {
        ORDINAL.with(|n| n.set(ordinal));
        let result = attempt();
        let remaining = ORDINAL.with(|n| n.replace(0));
        assert_eq!(initial(), baseline);
        assert_eq!(platform.cloexec(first), Ok(true));
        assert_eq!(platform.cloexec(keep), Ok(false));
        if remaining > 0 {
            assert!(ordinal > 12);
            assert_eq!(result, Ok(true));
            assert_eq!(submissions.get(), 1);
            assert_eq!(attempt(), Ok(true));
            assert_eq!(initial(), baseline);
            return;
        }
        assert_eq!(result, Err(Errno::ENOMEM), "ordinal {ordinal}");
        assert_eq!(submissions.get(), 0);
    }
    panic!("did not reach the final reservation");
}
