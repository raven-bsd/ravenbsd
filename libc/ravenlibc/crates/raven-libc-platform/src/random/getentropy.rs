// SPDX-License-Identifier: BSD-2-Clause
/*
 * Copyright (C) 2018 The Android Open Source Project
 * All rights reserved.
 *
 * Redistribution and use in source and binary forms, with or without
 * modification, are permitted provided that the following conditions
 * are met:
 *  * Redistributions of source code must retain the above copyright
 *    notice, this list of conditions and the following disclaimer.
 *  * Redistributions in binary form must reproduce the above copyright
 *    notice, this list of conditions and the following disclaimer in
 *    the documentation and/or other materials provided with the
 *    distribution.
 *
 * THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
 * "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
 * LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS
 * FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE
 * COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT,
 * INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING,
 * BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS
 * OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED
 * AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
 * OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT
 * OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
 * SUCH DAMAGE.
 */
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
// RavenBSD: transpiled from bionic:libc/bionic/getentropy.cpp @
// 731631f300090436d7f5df80d50b6275c8c60a93; the 256-byte limit and the fill loop
// are kept. The only crypto seed is the kernel `GETRANDOM` (`S:GETRANDOM*`); there is
// no `rand:`, clock, stack or userspace fallback. A failed, unseeded (`EAGAIN`) or short
// kernel read returns the error so callers fail closed.

//! `getentropy` and `getrandom` over the kernel `GETRANDOM`.

use core::sync::atomic::{AtomicBool, Ordering};

use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::types::Handle;

use crate::backend::SysBackend;
use crate::lock::Lock;
use crate::platform::Platform;

/// Maximum accepted length; anything larger is `EIO` (not `EINVAL`).
pub const GETENTROPY_MAX: usize = 256;

/// The kernel `GETRANDOM` seam; the only cryptographic seed source.
pub trait KernelRandom {
    /// Fill `buf` from the kernel CSPRNG; a short count or an error must be propagated.
    fn getrandom(&self, buf: &mut [u8], flags: u32) -> Result<usize, Errno>;
}

/// The real kernel syscall.
#[derive(Clone, Copy, Debug, Default)]
pub struct RealKernel;

impl KernelRandom for RealKernel {
    fn getrandom(&self, buf: &mut [u8], flags: u32) -> Result<usize, Errno> {
        raven_libc_sys::sys::getrandom(buf, flags)
    }
}

/// Whether the entropy source is still the weak userspace generator (H-5/A-sys-14).
static ENTROPY_WEAK: AtomicBool = AtomicBool::new(true);

/// Whether the current source is weak.
pub fn entropy_weak() -> bool {
    ENTROPY_WEAK.load(Ordering::Acquire)
}

/// Record that a successful kernel read made the source strong.
pub fn mark_strong() {
    ENTROPY_WEAK.store(false, Ordering::Release);
}

/// `getentropy` over the real kernel source.
pub fn getentropy<B: SysBackend, L: Lock>(
    _platform: &Platform<B, L>,
    buf: &mut [u8],
) -> Result<(), Errno> {
    getentropy_from(&RealKernel, buf)
}

/// `getentropy` over an arbitrary kernel seam.
///
/// A kernel error (`ENOSYS`, `EAGAIN`, another errno) or a short read is returned unchanged;
/// the buffer is never filled from a weak source.
fn getentropy_from<K: KernelRandom>(kernel: &K, buf: &mut [u8]) -> Result<(), Errno> {
    if buf.len() > GETENTROPY_MAX {
        return Err(Errno::EIO);
    }
    if buf.is_empty() {
        return Ok(());
    }
    match kernel.getrandom(buf, 0) {
        Ok(count) if count == buf.len() => {
            mark_strong();
            Ok(())
        }
        Ok(_) => Err(Errno::EIO),
        Err(error) => Err(error),
    }
}

/// A 32-byte seed for the hardening area, from the kernel `GETRANDOM` only.
pub fn seed<B: SysBackend, L: Lock>(_platform: &Platform<B, L>) -> Result<[u8; 32], Errno> {
    seed_from(&RealKernel)
}

/// The `seed` body over an arbitrary kernel seam.
fn seed_from<K: KernelRandom>(kernel: &K) -> Result<[u8; 32], Errno> {
    let mut seed = [0u8; 32];
    getentropy_from(kernel, &mut seed)?;
    Ok(seed)
}

/// `getrandom(buf, flags)` over the real kernel source.
pub fn getrandom<B: SysBackend, L: Lock>(
    _platform: &Platform<B, L>,
    buf: &mut [u8],
    flags: u32,
) -> Result<usize, Errno> {
    getrandom_from(&RealKernel, buf, flags)
}

/// `getrandom` over an arbitrary kernel seam.
///
/// The kernel caps one call at 256 bytes, so a larger request is served in 256-byte chunks. A
/// short chunk or any kernel error (`ENOSYS`, `EAGAIN`, ...) is returned; there is no weak
/// fallback.
fn getrandom_from<K: KernelRandom>(kernel: &K, buf: &mut [u8], flags: u32) -> Result<usize, Errno> {
    if flags & !0x7 != 0 {
        return Err(Errno::EINVAL);
    }
    let mut done = 0usize;
    while done < buf.len() {
        let end = done.saturating_add(GETENTROPY_MAX).min(buf.len());
        let chunk = buf.get_mut(done..end).ok_or(Errno::EIO)?;
        match kernel.getrandom(chunk, flags) {
            Ok(count) if count == chunk.len() => done = end,
            Ok(_) => return Err(Errno::EIO),
            Err(error) => return Err(error),
        }
    }
    Ok(buf.len())
}

/// The bytes read from a `rand:` handle; a diagnostic/test channel, never a crypto seed.
pub fn read_rand<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    len: usize,
) -> Result<Vec<u8>, Errno> {
    let handle = platform.random_handle()?;
    let mut out = alloc::vec![0u8; len];
    platform.backend().read(handle, &mut out)?;
    Ok(out)
}

/// Ensure the `rand:` handle is cached; a diagnostic channel, never a crypto seed.
pub fn cached_handle<B: SysBackend, L: Lock>(platform: &Platform<B, L>) -> Result<Handle, Errno> {
    platform.random_handle()
}

#[cfg(test)]
#[path = "getentropy_ut.rs"]
mod tests;
