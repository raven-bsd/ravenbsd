// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `read(2)`.
use core::ffi::{c_int, c_void};

use crate::personality_common::{EVENT_FDS, RealEvent, RealFdTable};

/// Read up to `count` bytes into `buffer`.
///
/// # Safety
/// `buffer` has `count` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn read(fd: c_int, buffer: *mut c_void, count: usize) -> isize {
    // SAFETY: the caller's buffer contract; a NULL with zero is the empty slice.
    let slice = unsafe { crate::ffi::cstr::slice_mut(buffer.cast(), count) };
    if crate::personality_common::is_eventfd(fd) {
        return crate::ffi::ret::platform_ssize(EVENT_FDS.with(|state| {
            raven_libc_personality_linux::eventfd::read(
                &RealFdTable,
                &mut RealEvent,
                state,
                fd,
                slice,
            )
        }));
    }
    // A POSIX `MSG_PEEK` on a net socket reads ahead and keeps the bytes in
    // the socket table (the net scheme has no peek).  `read` is normally the
    // platform streaming path, which does not see that table, so drain the
    // buffered head through the socket layer first; this keeps read-after-peek
    // byte-for-byte identical to recv-after-peek.  The OFD kind is checked
    // before the socket layer so file reads never initialise it.
    let platform = crate::ffi::platform::global();
    if platform
        .get(fd)
        .is_ok_and(|reference| reference.kind() == raven_libc_platform::fd::OfdKind::Socket)
        && crate::socket::with_net(|net| net.peek_pending(fd))
    {
        return match crate::socket::with_net(|net| {
            net.recvmsg(fd, &mut [], &mut [slice], &mut [], 0)
        }) {
            Ok(message) => isize::try_from(message.len).unwrap_or(isize::MAX),
            Err(error) => crate::ffi::ret::ssize(Err(error)),
        };
    }
    crate::ffi::ret::platform_ssize(platform.read(fd, slice))
}
