// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Shared helpers for the VF08 provider-lane isolation fixture.
//!
//! The fixture boots a controlled `slow:` provider and real `initfs:`/`ramfs:`
//! providers under one `vfsd`.  It holds one `slow:` page read at a barrier and
//! proves that unrelated mounts still complete.

#![no_std]

extern crate alloc;

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, map, prot};
use raven_initfs::Initfs;
use raven_rt::spawn::{SpawnOptions, spawn};

pub use raven_rt::sys::{syscall1, syscall2, syscall3, syscall4, syscall6};

/// Fixed address where `/init` maps its verified initfs image.
pub const INITFS_BASE: usize = 0x1000_0000;
/// One page.
pub const PAGE: usize = 4096;

/// Convert a raw syscall return into a handle.
pub fn handle(raw: isize) -> Result<Handle, Errno> {
    let value = Errno::from_ret(raw)?;
    u32::try_from(value)
        .map(Handle)
        .map_err(|_| Errno::EOVERFLOW)
}

/// Convert a raw syscall return into a plain result.
pub fn result(raw: isize) -> Result<usize, Errno> {
    Errno::from_ret(raw)
}

/// Map a range of a memory object at a kernel-chosen address.
pub fn map_object(
    object: Handle,
    offset: usize,
    len: usize,
    protection: usize,
    shared: bool,
) -> Result<usize, Errno> {
    let flags = map::pack(protection, if shared { map::SHARED } else { 0 });
    // SAFETY: MAP takes scalar handles, offsets and lengths; the kernel validates them.
    result(unsafe {
        syscall6(
            Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            object.0 as usize,
            offset,
            0,
            len,
            flags,
        )
    })
}

/// Unmap a process range.
pub fn unmap(address: usize, len: usize) -> Result<(), Errno> {
    // SAFETY: UNMAP takes scalar addresses.
    result(unsafe {
        syscall3(
            Syscall::UNMAP as usize,
            Handle::SELF_PROC.0 as usize,
            address,
            len,
        )
    })
    .map(|_| ())
}

/// Send one S11 CALL.
pub fn call(handle: Handle, request: &[u8], response: &mut [u8]) -> Result<usize, Errno> {
    result(unsafe {
        syscall6(
            Syscall::CALL as usize,
            handle.0 as usize,
            request.as_ptr() as usize,
            request.len(),
            response.as_mut_ptr() as usize,
            response.len(),
            0,
        )
    })
}

/// Map the verified initfs image read-only and return its bytes.
pub fn map_initfs_image() -> Result<&'static [u8], Errno> {
    // SAFETY: map one readable page of the initfs to read the C7 header, then unmap it.
    let page = result(unsafe {
        syscall6(
            Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            Handle::INITFS.0 as usize,
            0,
            0,
            PAGE,
            prot::READ,
        )
    })?;
    // SAFETY: the mapping is one readable page; the C7 header puts total_size at byte 40.
    let total = unsafe { ((page + 40) as *const u64).read_unaligned() as usize };
    let _ = result(unsafe {
        syscall3(
            Syscall::UNMAP as usize,
            Handle::SELF_PROC.0 as usize,
            page,
            PAGE,
        )
    });
    if total == 0 || !total.is_multiple_of(PAGE) {
        return Err(Errno::EINVAL);
    }
    let base = result(unsafe {
        syscall6(
            Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            Handle::INITFS.0 as usize,
            0,
            INITFS_BASE,
            total,
            map::pack(prot::READ, map::FIXED),
        )
    })?;
    // SAFETY: the loader mapped the validated initfs bytes at `base` for `total` bytes.
    Ok(unsafe { core::slice::from_raw_parts(base as *const u8, total) })
}

/// Spawn a child from the initfs image.
pub fn spawn_child(
    initfs: &Initfs<'_>,
    path: &str,
    args: &[&str],
) -> Result<Handle, raven_spawn::SpawnError> {
    let options = SpawnOptions { args, env: &[] };
    spawn(initfs, path, &options)
}

/// Wait for a scheme to become open.
pub fn wait_scheme(scheme: &str, attempts: usize) -> Result<(), Errno> {
    let client = raven_scheme::Client::new();
    for _ in 0..attempts {
        match client.open(scheme, 1) {
            Ok(handle) => {
                let _ = client.close(handle);
                return Ok(());
            }
            Err(Errno::ENOENT) => {
                let _ = raven_rt::nanosleep(1_000_000);
            }
            Err(error) => return Err(error),
        }
    }
    Err(Errno::ETIMEDOUT)
}

/// Pattern byte for file page `page`.
pub const fn pattern(page: u64) -> u8 {
    0xa0u8.wrapping_add(page as u8)
}

/// Fill one page with its pattern byte.
pub fn fill_page(page: u64, output: &mut [u8]) {
    output.fill(pattern(page));
}
