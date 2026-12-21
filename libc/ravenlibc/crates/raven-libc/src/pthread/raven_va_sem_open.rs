// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `sem_open(3)`.
use core::ffi::{c_char, c_int};

use raven_libc_abi::fcntl;
use raven_libc_platform::Errno;
use raven_libc_platform::mem::shm;
use raven_libc_thread::limits::SEM_VALUE_MAX;
use raven_libc_thread::sem;

use crate::stdio::va::{List, reader};
use crate::va::VaReaderExt;

crate::raven_variadic!(
    prefix: "",
    export: "sem_open",
    target: crate::pthread::sem_open::__raven_va_sem_open,
    named: 2
);

/// The variadic target: `sem_open(name, flags, mode, value)`.
///
/// # Safety
/// `name` is a NUL-terminated string; the trampoline built `list`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __raven_va_sem_open(
    name: *const c_char,
    flags: c_int,
    list: *mut List,
) -> *mut sem::Sem {
    if name.is_null() {
        crate::ffi::errno::set_platform(Errno::EINVAL);
        return core::ptr::null_mut();
    }
    let allowed = fcntl::O_CREAT | fcntl::O_EXCL;
    if flags & !allowed != 0 {
        crate::ffi::errno::set_platform(Errno::EINVAL);
        return core::ptr::null_mut();
    }
    // SAFETY: the caller supplies a NUL-terminated name.
    let bytes = unsafe { crate::ffi::cstr::slice(name) };
    let (mode, value) = if flags & fcntl::O_CREAT != 0 {
        // SAFETY: the trampoline's list carries the mode and value of a creating call.
        let mut values = unsafe { reader(list) };
        (values.next_i32(), values.next_i32())
    } else {
        (0, 0)
    };
    if !(0..=SEM_VALUE_MAX).contains(&value) {
        crate::ffi::errno::set_platform(Errno::EINVAL);
        return core::ptr::null_mut();
    }
    let header = match sem::named_header(value as u32) {
        Ok(header) => header,
        Err(error) => {
            crate::ffi::errno::set(error);
            return core::ptr::null_mut();
        }
    };
    match shm::sem_open(
        crate::ffi::platform::global(),
        bytes,
        flags as u32,
        mode as u32,
        &header,
    ) {
        Ok(addr) => {
            let sem = addr as *mut sem::Sem;
            // SAFETY: sem_open returns the page it just mapped; the marker check rejects a
            // backing file that is not a named semaphore before the handle escapes.
            if !unsafe { sem::is_named(&*sem) } {
                let _ = shm::sem_close(crate::ffi::platform::global(), addr);
                crate::ffi::errno::set_platform(Errno::EINVAL);
                return core::ptr::null_mut();
            }
            sem
        }
        Err(error) => {
            crate::ffi::errno::set_platform(error);
            core::ptr::null_mut()
        }
    }
}
