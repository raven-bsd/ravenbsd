// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The stdio `Env`: `raven-libc-stdio`'s [`SysFile`] and [`Lock`] seams over
//! `raven-libc-platform` (C56 module documentation says the shell wires the two).

#[cfg(not(target_os = "none"))]
use core::sync::atomic::AtomicUsize;
use core::sync::atomic::{AtomicI32, Ordering};
#[cfg(not(target_os = "none"))]
use std::sync::{Condvar, Mutex};

use raven_libc_abi::errno::Errno;
use raven_libc_stdio::traits::{Lock, StatLite, SysFile};

use super::platform;

/// The shell's stdio environment.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ShellEnv;

fn error(e: raven_libc_platform::Errno) -> Errno {
    Errno(e.0)
}

/// The 62-character `_gettemp` pad alphabet: FreeBSD `lib/libc/stdio/mktemp.c`
/// `_gettemp` @ `133344405f532bd54ff3629a77d4c4e062f01fdb` and NetBSD
/// `lib/libc/stdio/gettemp.c` `GETTEMP` @ `36eddebcc36cb0775aa2962005b9c05419a6ff01`,
/// both BSD-3-Clause (digits, upper case, lower case).
const PADCHAR: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Fill a six-character suffix with one `uniform_with(62)` draw per character,
/// the donor `_gettemp`/`GETTEMP` loop (`arc4random_uniform(sizeof(padchar)-1)`).
///
/// `uniform_with` is the donor's rejection distribution; the caller supplies the
/// draw source so the tests can script it.
fn suffix_with<F: FnMut() -> u32>(out: &mut [u8; 6], next: &mut F) {
    for slot in out.iter_mut() {
        let draw = raven_libc_rand::uniform_with(PADCHAR.len() as u32, next);
        *slot = PADCHAR.get(draw as usize).copied().unwrap_or(b'0');
    }
}

/// One 32-bit draw from the process `arc4random` state on the target.
#[cfg(target_os = "none")]
fn secure_next() -> u32 {
    let mut bytes = [0u8; 4];
    // SAFETY: `bytes` is a valid four-byte writable buffer; `arc4random_buf` fills exactly
    // `bytes.len()` bytes from the process CSPRNG.
    unsafe { crate::rand::arc4random_buf(bytes.as_mut_ptr().cast(), bytes.len()) };
    u32::from_ne_bytes(bytes)
}

/// Host-only test seam. The shipped `target_os = "none"` artifact uses the process
/// `arc4random_buf` above; host builds are test harnesses and never ship, so the fixed
/// sequence makes the alphabet and rejection tests deterministic.
#[cfg(not(target_os = "none"))]
fn secure_next() -> u32 {
    static INDEX: AtomicUsize = AtomicUsize::new(0);
    const SCRIPT: [u32; 8] = [0, 4, 61, 10, 35, 36, 9, 62];
    let index = INDEX.fetch_add(1, Ordering::Relaxed) & 7;
    SCRIPT.get(index).copied().unwrap_or(0)
}

impl SysFile for ShellEnv {
    fn read(&self, fd: i32, buf: &mut [u8]) -> Result<usize, Errno> {
        platform::global().read(fd, buf).map_err(error)
    }

    fn write(&self, fd: i32, buf: &[u8]) -> Result<usize, Errno> {
        platform::global().write(fd, buf).map_err(error)
    }

    fn write2(&self, fd: i32, a: &[u8], b: &[u8]) -> Result<usize, Errno> {
        match platform::global().writev(fd, &[a, b]) {
            Ok(count) => Ok(count),
            Err(raven_libc_platform::Errno::EINVAL) => {
                // A scheme server may refuse a two-part request; fall back to two writes.
                let first = platform::global().write(fd, a).map_err(error)?;
                if first == a.len() {
                    let second = platform::global().write(fd, b).map_err(error)?;
                    Ok(first.saturating_add(second))
                } else {
                    Ok(first)
                }
            }
            Err(other) => Err(error(other)),
        }
    }

    fn seek(&self, fd: i32, off: i64, whence: i32) -> Result<i64, Errno> {
        platform::global().lseek(fd, off, whence).map_err(error)
    }

    fn close(&self, fd: i32) -> Result<(), Errno> {
        platform::global().close(fd).map_err(error)
    }

    fn open(&self, path: &[u8], flags: i32, mode: u32) -> Result<i32, Errno> {
        platform::global()
            .open(path, flags as u32, mode)
            .map_err(error)
    }

    fn isatty(&self, fd: i32) -> bool {
        raven_libc_platform::tty::isatty(platform::global(), fd)
    }

    fn fstat(&self, fd: i32) -> Result<StatLite, Errno> {
        #[cfg(target_os = "none")]
        crate::stdlib::exit::trace(b"ffi-fstat-in=", fd as usize);
        let stat = platform::global().fstat(fd).map_err(error)?;
        #[cfg(target_os = "none")]
        crate::stdlib::exit::trace(b"ffi-fstat-out=", stat.st_blksize as usize);
        Ok(StatLite {
            mode: u32::from(stat.st_mode),
            blksize: u32::try_from(stat.st_blksize).unwrap_or(0),
            is_char_dev: u32::from(stat.st_mode) & raven_libc_abi::stat::S_IFMT
                == raven_libc_abi::stat::S_IFCHR,
        })
    }

    fn getfl(&self, fd: i32) -> Result<i32, Errno> {
        let value = platform::global()
            .fcntl(fd, raven_libc_abi::fcntl::F_GETFL, 0)
            .map_err(error)?;
        i32::try_from(value).map_err(|_| Errno::from_generated(raven_libc_abi::errno::EINVAL))
    }

    fn setfl(&self, fd: i32, flags: i32) -> Result<(), Errno> {
        platform::global()
            .fcntl(fd, raven_libc_abi::fcntl::F_SETFL, i64::from(flags))
            .map_err(error)?;
        Ok(())
    }

    fn unlink(&self, path: &[u8]) -> Result<(), Errno> {
        platform::global().unlink(path).map_err(error)
    }

    fn rmdir(&self, path: &[u8]) -> Result<(), Errno> {
        platform::global().rmdir(path).map_err(error)
    }

    fn rename(&self, old: &[u8], new: &[u8]) -> Result<(), Errno> {
        platform::global().rename(old, new).map_err(error)
    }

    fn pipe2(&self, flags: i32) -> Result<(i32, i32), Errno> {
        platform::global().pipe2(flags).map_err(error)
    }

    fn random_suffix(&self, out: &mut [u8; 6]) {
        suffix_with(out, &mut secure_next);
    }
}

/// The target wait: the existing thread/futex seam (`__wait`, musl `__wait.c`). It spins a
/// bounded 100 iterations, then parks in the kernel futex `WAIT` until the owner changes the
/// word; a spurious return re-tests the word, so the caller stays correct.
#[cfg(target_os = "none")]
fn target_wait(word: &AtomicI32, expected: i32) {
    raven_libc_thread::sync::wait::wait(
        &raven_libc_thread::raw::SysKernel,
        word,
        None,
        expected,
        true,
    );
}

/// The target wake: the thread/futex `WAKE` on the same word the owner released.
#[cfg(target_os = "none")]
fn target_wake(word: &AtomicI32, n: i32) {
    raven_libc_thread::sync::wait::wake(
        &raven_libc_thread::raw::SysKernel,
        word,
        u32::try_from(n).unwrap_or(0),
    );
}

/// Host builds are test harnesses and must never issue a Raven system-call number to Linux.
/// They park on one process-wide room, exactly like the stdio fake environment; the room lock
/// is held across the word check and the park, and `wake` takes it too, so a release cannot be
/// lost between the check and the park.
#[cfg(not(target_os = "none"))]
static HOST_WAIT: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

#[cfg(not(target_os = "none"))]
fn host_lock() -> std::sync::MutexGuard<'static, ()> {
    match HOST_WAIT.0.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[cfg(not(target_os = "none"))]
fn host_wait(word: &AtomicI32, expected: i32) {
    let mut guard = host_lock();
    while word.load(Ordering::Acquire) == expected {
        guard = match HOST_WAIT.1.wait(guard) {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
    }
}

#[cfg(not(target_os = "none"))]
fn host_wake() {
    let _guard = host_lock();
    HOST_WAIT.1.notify_all();
}

impl Lock for ShellEnv {
    fn tid(&self) -> i32 {
        // The stdio lock stores the owner in the low 30 bits, so a zero or repeated tid turns
        // every cross-thread acquisition into a false recursive hit. Use the pthread tid that
        // `raven-libc-thread` assigned to this thread; the main thread before TCB assignment
        // falls back to 1.
        let tid = raven_libc_thread::thread::current_tid(&raven_libc_thread::raw::SysKernel);
        nonzero_tid(tid)
    }

    fn wait(&self, word: &AtomicI32, expected: i32) {
        #[cfg(test)]
        WAIT_ENTRIES.fetch_add(1, Ordering::Relaxed);
        #[cfg(target_os = "none")]
        target_wait(word, expected);
        #[cfg(not(target_os = "none"))]
        host_wait(word, expected);
    }

    fn wake(&self, word: &AtomicI32, n: i32) {
        #[cfg(target_os = "none")]
        target_wake(word, n);
        #[cfg(not(target_os = "none"))]
        {
            let _ = (word, n);
            host_wake();
        }
    }

    fn threaded(&self) -> bool {
        // `need_locks` flips to non-zero when the first thread is created and back to zero only
        // when the last one exits; this is the same gate as musl's `__isthreaded`.
        raven_libc_thread::sync::lock::threaded()
    }
}

fn nonzero_tid(tid: i32) -> i32 {
    if tid == 0 { 1 } else { tid }
}

/// Test-only counters: one `wait` entry and one iteration of the owner-word spin. The host
/// fixture proves that a contended waiter parks instead of continuing to burn the owner word.
#[cfg(test)]
pub(crate) static WAIT_ENTRIES: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
pub(crate) static WAIT_SPINS: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

/// The one stdio environment value.
pub(crate) const ENV: ShellEnv = ShellEnv;

#[cfg(test)]
#[path = "env_ut.rs"]
mod tests;
