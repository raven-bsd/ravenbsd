// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `epoll_wait(2)`.
use core::ffi::c_int;

use raven_libc_personality_linux::epoll::{EpollEvent, LiveSource};
use raven_libc_personality_linux::seams::{Errno, Handle};
use raven_libc_platform::poll::LiveReadiness;

use crate::ffi::platform::global;
use crate::personality_common::{EPOLL, RealEvq, RealFdTable, ret_count, ret_int};

/// The platform's live scheme level and attached doorbell for the epoll wait.
///
/// A scheme socket answers `Call::Poll` with its current level; the attached notification
/// event is only the wake hint, exactly as the platform `poll` implementation treats them.
struct PlatformLive;

impl LiveSource for PlatformLive {
    fn level(&self, fd: i32) -> Option<LiveReadiness> {
        raven_libc_platform::poll::live_readiness(global(), fd)
    }

    fn doorbell(&self, fd: i32) -> Option<Handle> {
        raven_libc_platform::poll::doorbell(global(), fd)
    }

    fn now_ns(&self) -> u64 {
        raven_libc_platform::poll::monotonic_ns(global().backend())
    }
}

/// Wait for events.
///
/// # Safety
/// `events` points to `maxevents` writable `struct epoll_event` records.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn epoll_wait(
    epfd: c_int,
    events: *mut EpollEvent,
    maxevents: c_int,
    timeout: c_int,
) -> c_int {
    if maxevents <= 0 {
        return ret_int(Err(Errno::EINVAL));
    }
    if events.is_null() {
        return ret_int(Err(Errno::EFAULT));
    }
    let Ok(count) = usize::try_from(maxevents) else {
        return ret_int(Err(Errno::EINVAL));
    };
    // SAFETY: the caller granted `count` writable records.
    let out = unsafe { core::slice::from_raw_parts_mut(events, count) };
    ret_count(EPOLL.with(|table| {
        raven_libc_personality_linux::epoll::wait_live(
            &mut RealEvq,
            &RealFdTable,
            &PlatformLive,
            table,
            epfd,
            out,
            timeout,
        )
    }))
}
