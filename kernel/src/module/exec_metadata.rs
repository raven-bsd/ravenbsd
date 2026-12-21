// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Bounded copies of executable identity from the image activation path.

use alloc::{boxed::Box, vec::Vec};
use core::{ffi::c_int, ptr};

use raven_abi::errno::Errno;

use crate::sched;

// FreeBSD MAXCOMLEN; the C module ABI exposes NAME_MAX + 1 including NUL.
const NAME_MAX: usize = 19;
// Pinned FreeBSD's default kern.ps_arg_cache_limit, less its pargs header.
const ARGV_MAX: usize = 4096 / 16 - 12;

/// NUL-terminated name in the first NAME_MAX + 1 bytes, packed argv after it.
/// One bounded allocation; the process lock protects the entire snapshot.
pub(crate) struct ExecMetadata(Box<[u8]>);

impl ExecMetadata {
    pub(crate) fn try_clone(&self) -> Result<Self, Errno> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(self.0.len())
            .map_err(|_| Errno::ENOMEM)?;
        bytes.extend_from_slice(&self.0);
        Ok(Self(bytes.into_boxed_slice()))
    }

    pub(crate) fn try_new(path: &[u8], argv: &[&[u8]]) -> Result<Self, Errno> {
        let basename = path.rsplit(|&byte| byte == b'/').next().unwrap_or(path);
        let name_len = basename.len().min(NAME_MAX);
        let mut name = [0; NAME_MAX + 1];
        for (byte, &source) in name.iter_mut().take(name_len).zip(basename) {
            *byte = source;
        }

        let mut packed = Vec::new();
        let size = argv.iter().fold(0usize, |total, arg| {
            total.saturating_add(arg.len()).saturating_add(1)
        });
        let cached = if size <= ARGV_MAX { size } else { 0 };
        packed
            .try_reserve_exact(name.len().saturating_add(cached))
            .map_err(|_| Errno::ENOMEM)?;
        packed.extend_from_slice(&name);
        if cached != 0 {
            for arg in argv {
                packed.extend_from_slice(arg);
                packed.push(0);
            }
        }
        Ok(Self(packed.into_boxed_slice()))
    }

    fn bytes(&self, arguments: bool) -> Result<&[u8], Errno> {
        let (name, argv) = self.0.split_at_checked(NAME_MAX + 1).ok_or(Errno::EINVAL)?;
        if !arguments {
            let end = name.iter().position(|&b| b == 0).ok_or(Errno::EINVAL)?;
            name.get(..=end).ok_or(Errno::EINVAL)
        } else if argv.is_empty() {
            Err(Errno::ENOENT)
        } else {
            Ok(argv)
        }
    }
}

pub(super) unsafe extern "C" fn copy_exec_metadata(
    arguments: bool,
    dest: *mut u8,
    capacity: usize,
    written: *mut usize,
) -> c_int {
    if written.is_null() || (capacity != 0 && dest.is_null()) {
        return c_int::from(Errno::EINVAL.0);
    }
    let result = sched::with_current_thread_nosleep(|thread| {
        let snapshot = thread
            .process
            .exec_metadata
            .try_lock()
            .ok_or(Errno::EAGAIN)?;
        let bytes = snapshot.bytes(arguments)?;
        if capacity == 0 || (arguments && capacity < bytes.len()) {
            return Err(Errno::ENOSPC);
        }
        let size = bytes.len().min(capacity);
        let prefix = size.saturating_sub(1);
        // SAFETY: the module supplies non-overlapping writable storage for `capacity`
        // bytes and one length. The try-lock keeps the source alive through the copy.
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), dest, prefix);
            dest.add(prefix).write(0);
            written.write(size);
        }
        Ok(())
    })
    .unwrap_or(Err(Errno::ENOENT));
    result.map_or_else(|error| c_int::from(error.0), |()| 0)
}
