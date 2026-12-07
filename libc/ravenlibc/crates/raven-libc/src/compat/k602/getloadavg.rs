// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use core::ffi::{c_int, c_void};

use raven_abi::types::fcntl::{RDLCK, RecordLock, UNLCK, WRLCK};
use raven_libc_abi::misc::{LOCK_EX, LOCK_NB, LOCK_SH, LOCK_UN};

/// `getloadavg`: no load-average primitive; `-1` with `ENOSYS`.
///
/// # Safety
/// The caller provides up to `nelem` writable doubles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getloadavg(_loadavg: *mut f64, _nelem: c_int) -> c_int {
    enosys()
}

/// `getrandom`: the real platform entropy path.
///
/// # Safety
/// `buf`/`buflen` follow the C getrandom contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getrandom(buf: *mut c_void, buflen: usize, flags: u32) -> isize {
    if buf.is_null() {
        return fail(Errno::EFAULT) as isize;
    }
    // SAFETY: the caller's writable buffer.
    let out = unsafe { core::slice::from_raw_parts_mut(buf.cast::<u8>(), buflen) };
    match raven_libc_platform::random::getrandom(crate::ffi::platform::global(), out, flags) {
        Ok(count) => isize::try_from(count).unwrap_or(isize::MAX),
        Err(error) => fail(error) as isize,
    }
}

/// BSD `flock` wire command: non-blocking, whole-file, owned by the open file description.
const FLOCK: u32 = 8;
/// BSD `flock` wire command: blocking, whole-file, owned by the open file description.
const FLOCKW: u32 = 9;

/// `flock`: a BSD advisory lock owned by the open file description.
///
/// `LOCK_UN` releases the description's lock, `LOCK_EX`/`LOCK_SH` take an exclusive/shared
/// whole-file lock and `LOCK_NB` makes a conflicting request return `EWOULDBLOCK`. The kernel
/// keys the lock by the file description, so duplicated descriptors share it and the last close
/// releases it.
///
/// # Safety
/// The descriptor is read through the libc table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flock(fd: c_int, operation: c_int) -> c_int {
    match flock_apply(fd, operation) {
        Ok(()) => 0,
        Err(error) => fail(error),
    }
}

fn flock_apply(fd: c_int, operation: c_int) -> Result<(), Errno> {
    let kind = if operation & LOCK_UN != 0 {
        UNLCK
    } else if operation & LOCK_EX != 0 {
        WRLCK
    } else if operation & LOCK_SH != 0 {
        RDLCK
    } else {
        return Err(Errno::EBADF);
    };
    if kind == UNLCK {
        return Ok(());
    }
    let command = if kind != UNLCK && operation & LOCK_NB == 0 {
        FLOCKW
    } else {
        FLOCK
    };
    let platform = crate::ffi::platform::global();
    let handle = {
        let reference = platform.get(fd)?;
        let handle = reference.handle();
        drop(reference);
        handle
    };
    let mut lock = RecordLock {
        l_type: kind,
        l_whence: 0,
        l_start: 0,
        l_len: 0,
        l_pid: 0,
    };
    raven_libc_sys::sys::record_lock(handle, command, &mut lock)
}

/// `__fseterr`: set the FILE error indicator through the real stdio glue.
///
/// # Safety
/// `file` is a FILE from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __fseterr(file: *mut c_void) {
    // SAFETY: the caller's FILE contract.
    let file: &raven_libc_stdio::File<crate::ffi::env::ShellEnv> =
        raven_libc_stdio::file_from_ptr(file.cast());
    raven_libc_stdio::ext::__fseterr(file);
}
