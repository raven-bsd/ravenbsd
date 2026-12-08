// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The allocator instantiation: the backend selected by the build profile over the syscall page
//! provider, a spin lock and the shell's `errno` cell.
//!
//! This is seam glue, not allocator logic: every rule lives in `raven-libc-malloc` (C49). The
//! `base` profile's `hardened-malloc` feature selects the OpenBSD-derived backend; an explicit
//! `tiny` profile selects the picolibc backend and takes precedence because `base` also enables
//! hardened. A build with neither feature is rejected below.

use core::sync::atomic::{AtomicBool, Ordering};

#[cfg(feature = "tiny")]
use raven_libc_malloc::Tiny;
use raven_libc_malloc::compat::{Mallinfo, Mallinfo2};
use raven_libc_malloc::{Api, Lock, PageProvider, Platform};
#[cfg(all(not(feature = "tiny"), feature = "hardened-malloc"))]
use raven_libc_malloc::{Entropy, Hardened};
use raven_libc_sys::pages::SysPageProvider;

/// The non-allocating page provider over `MAP`/`UNMAP`/`PROTECT`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Pages;

impl PageProvider for Pages {
    fn page_size(&self) -> usize {
        SysPageProvider::new().page_size()
    }

    fn map_pages(&self, len: usize, align: usize, prot: u8) -> Option<usize> {
        let mapped = SysPageProvider::new().map_pages(len, align, prot);
        if mapped.is_none() {
            // SAFETY: DEBUG_WRITE takes a scalar pointer+length and only reads the buffer.
            unsafe {
                let _ = raven_libc_sys::arch::syscall2(
                    raven_abi_syscall::DEBUG_WRITE,
                    b"S898: provider map failed\n".as_ptr() as usize,
                    26,
                );
            }
            let probe = raven_libc_sys::sys::map(
                raven_abi::types::Handle::SELF_PROC,
                raven_abi::types::Handle::NONE,
                0,
                0,
                4096,
                u32::from(raven_abi::types::prot::READ | raven_abi::types::prot::WRITE),
                0,
            );
            let mut line = [0u8; 32];
            line[0..21].copy_from_slice(b"S898: probe errno=");
            let code = match probe {
                Ok(_) => 0u16,
                Err(error) => error.0,
            };
            line[21] = b'0' + ((code / 100) % 10) as u8;
            line[22] = b'0' + ((code / 10) % 10) as u8;
            line[23] = b'0' + (code % 10) as u8;
            line[24] = b'\n';
            // SAFETY: DEBUG_WRITE reads the 25-byte line above.
            unsafe {
                let _ = raven_libc_sys::arch::syscall2(
                    raven_abi_syscall::DEBUG_WRITE,
                    line.as_ptr() as usize,
                    25,
                );
            }
        }
        mapped
    }

    fn map_exact(&self, hint: usize, len: usize) -> Option<usize> {
        SysPageProvider::new().map_exact(hint, len)
    }

    fn unmap(&self, addr: usize, len: usize) -> bool {
        SysPageProvider::new().unmap(addr, len)
    }

    fn protect(&self, addr: usize, len: usize, prot: u8) -> bool {
        SysPageProvider::new().protect(addr, len, prot)
    }

    fn seal(&self, addr: usize, len: usize) -> bool {
        SysPageProvider::new().seal(addr, len)
    }
}

/// The allocator's lock registry: one spin word per pool index.
#[derive(Debug, Default)]
pub(crate) struct Spin {
    words: [AtomicBool; 32],
}

impl Spin {
    /// A fresh registry.
    pub(crate) const fn new() -> Self {
        Self {
            words: [const { AtomicBool::new(false) }; 32],
        }
    }
}

impl Lock for Spin {
    fn lock(&self, index: usize) {
        let Some(word) = self.words.get(index) else {
            return;
        };
        while word.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
    }

    fn unlock(&self, index: usize) {
        if let Some(word) = self.words.get(index) {
            word.store(false, Ordering::Release);
        }
    }

    fn reset(&self, index: usize) {
        self.unlock(index);
    }
}

/// The allocator's view of the process.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Hooks;

impl Platform for Hooks {
    fn thread_id(&self) -> usize {
        match raven_libc_sys::sys::thread_self() {
            Ok(tid) => tid as usize,
            Err(_) => {
                self.write_stderr(b"thread identity unavailable\n");
                self.abort()
            }
        }
    }

    fn set_errno(&self, e: i32) {
        crate::ffi::errno::set_raw(e);
    }

    fn get_errno(&self) -> i32 {
        crate::ffi::errno::get()
    }

    fn write_stderr(&self, b: &[u8]) {
        let message = b"libc: allocator: ";
        // SAFETY: `DEBUG_WRITE` reads both buffers for their stated lengths and returns a
        // scalar; the slices outlive the call.
        unsafe {
            let _ = raven_libc_sys::arch::syscall2(
                raven_abi_syscall::DEBUG_WRITE,
                message.as_ptr() as usize,
                message.len(),
            );
            let _ = raven_libc_sys::arch::syscall2(
                raven_abi_syscall::DEBUG_WRITE,
                b.as_ptr() as usize,
                b.len(),
            );
        }
    }

    fn abort(&self) -> ! {
        raven_libc_sys::sys::exit(134)
    }

    fn progname(&self) -> &[u8] {
        b"libc"
    }

    fn process_id(&self) -> u32 {
        u32::try_from(crate::process::getpid::getpid()).unwrap_or(0)
    }

    fn mallinfo(&self) -> Mallinfo {
        Mallinfo::default()
    }

    fn mallinfo2(&self) -> Mallinfo2 {
        Mallinfo2::default()
    }
}

/// The hardened backend's entropy source: the kernel `GETRANDOM`, fail-closed.
///
/// The allocator initialises before the platform and its fd table exist, so this must be the raw
/// syscall; `crate::ffi::platform::global()` allocates the fd table and would re-enter malloc.
#[cfg(all(not(feature = "tiny"), feature = "hardened-malloc"))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Random;

#[cfg(all(not(feature = "tiny"), feature = "hardened-malloc"))]
impl Entropy for Random {
    fn fill(&self, buffer: &mut [u8]) -> bool {
        match raven_libc_sys::sys::getrandom(buffer, 0) {
            Ok(count) => count == buffer.len(),
            Err(_) => false,
        }
    }
}

/// The `DEBUG_WRITE` syscall number without a `raven-abi` dependency in the shell.
mod raven_abi_syscall {
    /// `raven_abi::syscall::Syscall::DEBUG_WRITE`.
    pub(crate) const DEBUG_WRITE: usize = 0x03;
}

/// The one hardened allocator of the process.
#[cfg(all(not(feature = "tiny"), feature = "hardened-malloc"))]
static HEAP: Api<Hardened<Pages, Spin, Random, Hooks>, Hooks> =
    Api::new(Hardened::new(Pages, Spin::new(), Random, Hooks, b""), Hooks);

/// The one tiny allocator of the process.
#[cfg(feature = "tiny")]
static HEAP: Api<Tiny<Pages, Spin, Hooks>, Hooks> =
    Api::new(Tiny::new(Pages, Spin::new(), Hooks), Hooks);

#[cfg(not(any(feature = "tiny", feature = "hardened-malloc")))]
compile_error!("raven-libc: select `tiny` or `hardened-malloc` for the allocator");

/// The allocator front end.
#[cfg(all(not(feature = "tiny"), feature = "hardened-malloc"))]
pub(crate) fn api() -> &'static Api<Hardened<Pages, Spin, Random, Hooks>, Hooks> {
    &HEAP
}

/// The allocator front end.
#[cfg(feature = "tiny")]
pub(crate) fn api() -> &'static Api<Tiny<Pages, Spin, Hooks>, Hooks> {
    &HEAP
}
