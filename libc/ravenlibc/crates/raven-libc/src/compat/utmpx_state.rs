// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Shared state and real-file seam of the `utmp`/`utmpx` exports (the donors'
//! file-scope `FILE *fp`, `struct utmp ut`, `utfile` and `readonly`).

#![allow(clippy::unreachable)] // the slot is initialised immediately above the match

use core::ffi::{c_char, c_int, c_void};

use raven_libc_abi::errno::Errno;
use raven_libc_compat::seams::UtmpIo as UtmpIoSeam;
use raven_libc_compat::utmpx::{Utmp, UtmpDb, Utmpx};

/// `O_RDONLY`.
const O_RDONLY: c_int = 0;
/// `O_WRONLY`.
const O_WRONLY: c_int = 1;
/// `O_RDWR`.
const O_RDWR: c_int = 2;
/// `O_APPEND`.
const O_APPEND: c_int = 0x8;
/// `O_CREAT`.
const O_CREAT: c_int = 0x200;
/// `LOCK_EX`.
const LOCK_EX: c_int = 2;
/// `LOCK_UN`.
const LOCK_UN: c_int = 8;
/// `SEEK_SET`.
const SEEK_SET: c_int = 0;
/// `SEEK_END`.
const SEEK_END: c_int = 2;

unsafe extern "C" {
    fn lseek(fd: c_int, offset: i64, whence: c_int) -> i64;
    fn ftruncate(fd: c_int, length: i64) -> c_int;
    fn fsync(fd: c_int) -> c_int;
    fn flock(fd: c_int, operation: c_int) -> c_int;
    fn gettimeofday(timeval: *mut i64, timezone: *mut c_void) -> c_int;
}

static mut UTMP_DB: Option<UtmpDb> = None;

/// The process-wide backend state (the donors' file-scope globals).
pub(crate) unsafe fn db<'a>() -> &'a mut UtmpDb {
    // SAFETY: the C utmp API is not re-entrant; this is the donor's own global state.
    let slot = &raw mut UTMP_DB;
    if unsafe { (*slot).is_none() } {
        unsafe { *slot = Some(UtmpDb::new()) };
    }
    match unsafe { (*slot).as_mut() } {
        Some(database) => database,
        None => unreachable!(),
    }
}

/// The real C file seam.
pub(crate) struct RealUtmpIo;

fn path_buffer(path: &[u8]) -> Option<[c_char; 4096]> {
    if path.len() >= 4096 {
        return None;
    }
    let mut buffer = [0 as c_char; 4096];
    for (slot, byte) in buffer.iter_mut().zip(path.iter()) {
        *slot = *byte as c_char;
    }
    buffer[path.len()] = 0;
    Some(buffer)
}

impl UtmpIoSeam for RealUtmpIo {
    fn open(
        &mut self,
        path: &[u8],
        read: bool,
        write: bool,
        create: bool,
        append: bool,
    ) -> Result<i32, Errno> {
        let name = path_buffer(path).ok_or(Errno(raven_libc_abi::errno::ENAMETOOLONG as u16))?;
        let mut flags = if write && read {
            O_RDWR
        } else if write {
            O_WRONLY
        } else {
            O_RDONLY
        };
        if create {
            flags |= O_CREAT;
        }
        if append {
            flags |= O_APPEND;
        }
        // SAFETY: `name` is a NUL-terminated path and the mode is the donor's 0644.
        let fd = unsafe { super::open(name.as_ptr(), flags, 0o644) };
        if fd < 0 {
            return Err(Errno(crate::ffi::errno::get().max(0) as u16));
        }
        Ok(fd)
    }

    fn read_at(&mut self, handle: i32, offset: u64, out: &mut [u8]) -> Result<usize, Errno> {
        let offset =
            i64::try_from(offset).map_err(|_| Errno(raven_libc_abi::errno::EINVAL as u16))?;
        // SAFETY: `handle` is an open descriptor.
        if unsafe { lseek(handle, offset, SEEK_SET) } < 0 {
            return Err(Errno(crate::ffi::errno::get().max(0) as u16));
        }
        let mut total = 0usize;
        while total < out.len() {
            // SAFETY: the descriptor is open and the remaining slice is writable.
            let count =
                unsafe { super::read(handle, out[total..].as_mut_ptr().cast(), out.len() - total) };
            if count < 0 {
                return Err(Errno(crate::ffi::errno::get().max(0) as u16));
            }
            if count == 0 {
                break;
            }
            total += usize::try_from(count).unwrap_or(0);
        }
        Ok(total)
    }

    fn write_at(&mut self, handle: i32, offset: u64, data: &[u8]) -> Result<usize, Errno> {
        let offset =
            i64::try_from(offset).map_err(|_| Errno(raven_libc_abi::errno::EINVAL as u16))?;
        // SAFETY: `handle` is an open descriptor.
        if unsafe { lseek(handle, offset, SEEK_SET) } < 0 {
            return Err(Errno(crate::ffi::errno::get().max(0) as u16));
        }
        let mut total = 0usize;
        while total < data.len() {
            // SAFETY: the descriptor is open and the remaining slice is readable.
            let count =
                unsafe { super::write(handle, data[total..].as_ptr().cast(), data.len() - total) };
            if count < 0 {
                return Err(Errno(crate::ffi::errno::get().max(0) as u16));
            }
            if count == 0 {
                break;
            }
            total += usize::try_from(count).unwrap_or(0);
        }
        Ok(total)
    }

    fn size(&mut self, handle: i32) -> Result<u64, Errno> {
        // SAFETY: `handle` is an open descriptor.
        let end = unsafe { lseek(handle, 0, SEEK_END) };
        if end < 0 {
            return Err(Errno(crate::ffi::errno::get().max(0) as u16));
        }
        Ok(end as u64)
    }

    fn truncate(&mut self, handle: i32, len: u64) -> Result<(), Errno> {
        let length = i64::try_from(len).map_err(|_| Errno(raven_libc_abi::errno::EINVAL as u16))?;
        // SAFETY: `handle` is an open descriptor.
        if unsafe { ftruncate(handle, length) } < 0 {
            return Err(Errno(crate::ffi::errno::get().max(0) as u16));
        }
        Ok(())
    }

    fn sync(&mut self, handle: i32) -> Result<(), Errno> {
        // SAFETY: `handle` is an open descriptor.
        if unsafe { fsync(handle) } < 0 {
            return Err(Errno(crate::ffi::errno::get().max(0) as u16));
        }
        Ok(())
    }

    fn lock(&mut self, handle: i32) -> Result<(), Errno> {
        // SAFETY: `handle` is an open descriptor.
        if unsafe { flock(handle, LOCK_EX) } < 0 {
            return Err(Errno(crate::ffi::errno::get().max(0) as u16));
        }
        Ok(())
    }

    fn unlock(&mut self, handle: i32) -> Result<(), Errno> {
        // SAFETY: `handle` is an open descriptor.
        if unsafe { flock(handle, LOCK_UN) } < 0 {
            return Err(Errno(crate::ffi::errno::get().max(0) as u16));
        }
        Ok(())
    }

    fn close(&mut self, handle: i32) {
        // SAFETY: `handle` is an open descriptor owned by this seam.
        let _ = unsafe { super::close(handle) };
    }

    fn now(&mut self) -> (i64, i64) {
        let mut time = [0i64; 2];
        // SAFETY: `time` is a writable `struct timeval` (two 64-bit words).
        unsafe { gettimeofday(time.as_mut_ptr(), core::ptr::null_mut()) };
        (time[0], time[1])
    }
}

const ZERO_UTMP: Utmp = Utmp {
    ut_type: 0,
    ut_pid: 0,
    ut_line: [0; 32],
    ut_id: [0; 4],
    ut_user: [0; 32],
    ut_host: [0; 256],
    ut_exit: raven_libc_compat::utmpx::ExitStatus {
        e_termination: 0,
        e_exit: 0,
    },
    ut_session: 0,
    ut_tv: raven_libc_compat::utmpx::UtmpTimeval {
        tv_sec: 0,
        tv_usec: 0,
    },
    ut_addr_v6: [0; 4],
    reserved: [0; 20],
};

const ZERO_UTMPX: Utmpx = Utmpx {
    ut_type: 0,
    pad1: 0,
    ut_pid: 0,
    ut_line: [0; 32],
    ut_id: [0; 4],
    ut_user: [0; 32],
    ut_host: [0; 256],
    ut_exit: raven_libc_compat::utmpx::ExitStatus {
        e_termination: 0,
        e_exit: 0,
    },
    ut_session: 0,
    pad2: 0,
    ut_tv: [0; 2],
    ut_addr_v6: [0; 4],
    reserved: [0; 20],
};

#[repr(C, align(4))]
struct OutUtmp(Utmp);
#[repr(C, align(8))]
struct OutUtmpx(Utmpx);

static mut OUT_UTMP: OutUtmp = OutUtmp(ZERO_UTMP);
static mut OUT_UTMPX: OutUtmpx = OutUtmpx(ZERO_UTMPX);

/// Copy `record` into the static return slot and expose its C pointer.
pub(crate) fn store_utmp(record: &Utmp) -> *mut c_void {
    // SAFETY: one process-wide return slot, written before the pointer is returned.
    let slot = &raw mut OUT_UTMP;
    unsafe { (*slot).0 = *record };
    slot.cast::<c_void>()
}

/// Copy `record` into the static return slot and expose its C pointer.
pub(crate) fn store_utmpx(record: &Utmpx) -> *mut c_void {
    // SAFETY: one process-wide return slot, written before the pointer is returned.
    let slot = &raw mut OUT_UTMPX;
    unsafe { (*slot).0 = *record };
    slot.cast::<c_void>()
}

/// Read a caller's `struct utmp`.
///
/// # Safety
/// `pointer` is null or points to a readable `struct utmp`.
pub(crate) unsafe fn utmp<'a>(pointer: *const c_void) -> Option<&'a Utmp> {
    if pointer.is_null() {
        None
    } else {
        // SAFETY: the caller's `struct utmp` has the shipped layout.
        Some(unsafe { &*pointer.cast::<Utmp>() })
    }
}

/// Read a caller's `struct utmpx`.
///
/// # Safety
/// `pointer` is null or points to a readable `struct utmpx`.
pub(crate) unsafe fn utmpx<'a>(pointer: *const c_void) -> Option<&'a Utmpx> {
    if pointer.is_null() {
        None
    } else {
        // SAFETY: the caller's `struct utmpx` has the shipped layout.
        Some(unsafe { &*pointer.cast::<Utmpx>() })
    }
}

/// Set `errno` from an [`Errno`].
pub(crate) fn fail(error: Errno) -> c_int {
    // SAFETY: the errno cell is this thread's.
    unsafe { super::set_errno(c_int::from(error.0)) };
    -1
}

#[cfg(test)]
#[path = "utmpx_state_ut.rs"]
mod tests;
