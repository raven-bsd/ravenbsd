// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Bounded copies of executable identity from the image activation path.

use alloc::vec::Vec;
use core::{ffi::c_int, ptr};

use raven_abi::errno::Errno;

use crate::sched;

// FreeBSD MAXCOMLEN; the C module ABI exposes NAME_MAX + 1 including NUL.
const NAME_MAX: usize = 19;
// Pinned FreeBSD's default kern.ps_arg_cache_limit, less its pargs header.
const ARGV_MAX: usize = 4096 / 16 - 12;

pub(crate) struct ExecMetadata {
    name: [u8; NAME_MAX + 1],
    name_len: usize,
    argv: Vec<u8>,
}

impl ExecMetadata {
    pub(crate) fn new(path: &[u8], argv: &[&[u8]]) -> Self {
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
        if size <= ARGV_MAX && packed.try_reserve_exact(size).is_ok() {
            for arg in argv {
                packed.extend_from_slice(arg);
                packed.push(0);
            }
        }
        Self {
            name,
            name_len,
            argv: packed,
        }
    }

    fn bytes(&self, arguments: bool) -> Result<&[u8], Errno> {
        if !arguments {
            self.name.get(..=self.name_len).ok_or(Errno::EINVAL)
        } else if self.argv.is_empty() {
            Err(Errno::ENOENT)
        } else {
            Ok(&self.argv)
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
