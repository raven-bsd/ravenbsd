// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Kernel-backed random source for the `rand:` device.
//!
//! A read fills the caller buffer from the kernel `GETRANDOM` syscall (`0x08`, S72). The kernel
//! owns the boot-seeded CSPRNG; this server does not seed or mix its own generator. A failed or
//! short syscall is returned as its errno (`EAGAIN`, `ENOSYS`, `EIO`, ...), never replaced by a
//! clock, stack or userspace PRNG fallback.

#![cfg_attr(not(test), no_std)]
#![deny(unsafe_code)]
#![warn(missing_docs)]

use raven_abi::errno::Errno;

/// `GETRANDOM` syscall number (`kernel/src/syscall/basic.rs`).
pub const GETRANDOM: usize = 0x08;

/// A source that fills a byte slice from the kernel random pool.
pub trait GetRandom {
    /// Fill `out`; return the number of bytes the kernel supplied or its errno.
    fn getrandom(&mut self, out: &mut [u8]) -> Result<usize, Errno>;
}

/// The production source: the kernel `GETRANDOM` syscall.
pub struct KernelRandom;

impl GetRandom for KernelRandom {
    #[cfg(target_os = "none")]
    #[allow(unsafe_code)]
    fn getrandom(&mut self, out: &mut [u8]) -> Result<usize, Errno> {
        if out.is_empty() {
            return Ok(0);
        }
        // SAFETY: `out` is a live writable slice and the kernel validates the user window and
        // copies at most `out.len()` bytes into it through the fault-safe usercopy layer.
        let raw =
            unsafe { raven_rt::sys::syscall3(GETRANDOM, out.as_mut_ptr() as usize, out.len(), 0) };
        Errno::from_ret(raw)
    }

    #[cfg(not(target_os = "none"))]
    fn getrandom(&mut self, _out: &mut [u8]) -> Result<usize, Errno> {
        Err(Errno::ENOSYS)
    }
}

/// A random source that returns exactly the bytes the kernel supplied.
pub struct Source<S: GetRandom> {
    source: S,
}

impl<S: GetRandom> Source<S> {
    /// Create a source over `source`.
    pub fn new(source: S) -> Self {
        Self { source }
    }

    /// Fill `out` from the kernel source. A short fill is `EIO`; an empty request is a no-op.
    pub fn fill(&mut self, out: &mut [u8]) -> Result<usize, Errno> {
        if out.is_empty() {
            return Ok(0);
        }
        let filled = self.source.getrandom(out)?;
        if filled != out.len() {
            return Err(Errno::EIO);
        }
        Ok(filled)
    }

    /// The underlying source, for diagnostics and tests.
    pub fn source(&self) -> &S {
        &self.source
    }
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
