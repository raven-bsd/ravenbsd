// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `res_send(3)` over the resolver's C51 message send path.

use core::ffi::c_int;

use raven_libc_abi::errno::Errno;
use raven_libc_net::ErrnoExt;
use raven_libc_resolv::NO_RECOVERY;

/// `res_send(3)`.
///
/// # Safety
/// `msg` is readable for `msglen` bytes and `answer` is writable for `anslen` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn res_send(
    msg: *const u8,
    msglen: c_int,
    answer: *mut u8,
    anslen: c_int,
) -> c_int {
    if msg.is_null() || answer.is_null() || msglen <= 0 || anslen < 0 {
        crate::ffi::errno::set(Errno::EINVAL);
        // SAFETY: the process h_errno cell is the same one __h_errno_location exposes.
        unsafe { crate::netdb::h_errno::h_errno = NO_RECOVERY };
        return -1;
    }
    let (Ok(msglen), Ok(anslen)) = (usize::try_from(msglen), usize::try_from(anslen)) else {
        crate::ffi::errno::set(Errno::EINVAL);
        // SAFETY: as above.
        unsafe { crate::netdb::h_errno::h_errno = NO_RECOVERY };
        return -1;
    };
    // SAFETY: the caller's readable message contract.
    let msg = unsafe { core::slice::from_raw_parts(msg, msglen) };
    // SAFETY: the caller granted `anslen` writable bytes.
    let answer = unsafe { core::slice::from_raw_parts_mut(answer, anslen) };
    match crate::netdb::records::resolver_send(msg, answer) {
        Ok(length) => c_int::try_from(length).unwrap_or(c_int::MAX),
        Err(error) => {
            crate::ffi::errno::set_raw(error.errno);
            // SAFETY: as above.
            unsafe { crate::netdb::h_errno::h_errno = error.h_errno };
            -1
        }
    }
}

#[cfg(test)]
#[path = "res_send_ut.rs"]
mod tests;
