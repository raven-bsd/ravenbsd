// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raw syscall instructions and the typed `raven-abi` wrappers.
#![allow(clippy::missing_safety_doc)] // every raw wrapper shares syscall0's safety contract.

use core::sync::atomic::AtomicU32;

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, Rights, Timespec, clock, futex, map, memobj, prot};
use raven_abi::uname::Uname;

use crate::sync::Mutex;

/// Read from the kernel's qualified random pool without waiting for entropy.
pub fn getrandom_nonblock(out: &mut [u8]) -> Result<usize, Errno> {
    getrandom_flags(out, 1)
}

/// Read from the kernel's qualified random pool, allowing the kernel to attempt qualification.
pub fn getrandom(out: &mut [u8]) -> Result<usize, Errno> {
    getrandom_flags(out, 0)
}

fn getrandom_flags(out: &mut [u8], flags: usize) -> Result<usize, Errno> {
    const GETRANDOM: usize = 0x08;
    if out.is_empty() {
        return Ok(0);
    }
    // SAFETY: GETRANDOM writes at most `out.len()` bytes to the supplied live buffer.
    let result = unsafe { syscall3(GETRANDOM, out.as_mut_ptr() as usize, out.len(), flags) };
    Errno::from_ret(result)
}

/// Raw syscall with no arguments.
///
/// # Safety
///
/// The caller must use a valid `raven-abi` syscall number and satisfy its pointer arguments.
pub unsafe fn syscall0(nr: usize) -> isize {
    #[cfg(target_arch = "x86_64")]
    {
        let ret: isize;
        // SAFETY: `syscall` follows the raven-abi convention: number in `rax`, arguments
        // in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`, and the result in `rax`.
        unsafe {
            core::arch::asm!(
                "syscall",
                inlateout("rax") nr as isize => ret,
                clobber_abi("C"),
                options(nostack),
            );
        }
        ret
    }
    #[cfg(target_arch = "aarch64")]
    {
        let ret: usize;
        // SAFETY: `svc #0` follows the raven-abi convention: number in `x8`, arguments
        // in `x0..x5`, and the result in `x0`.
        unsafe {
            core::arch::asm!(
                "svc 0",
                in("x8") nr,
                lateout("x0") ret,
                options(nostack),
            );
        }
        ret as isize
    }
    #[cfg(target_arch = "riscv64")]
    {
        let ret: usize;
        // SAFETY: `ecall` follows the raven-abi convention: number in `a7`, arguments
        // in `a0..a5`, and the result in `a0`.
        unsafe {
            core::arch::asm!(
                "ecall",
                in("a7") nr,
                lateout("a0") ret,
                options(nostack),
            );
        }
        ret as isize
    }
}

/// Raw syscall with one argument.
///
/// # Safety
///
/// See [`syscall0`].
pub unsafe fn syscall1(nr: usize, a0: usize) -> isize {
    #[cfg(target_arch = "x86_64")]
    {
        let ret: isize;
        // SAFETY: `syscall` follows the raven-abi convention: number in `rax`, arguments
        // in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`, and the result in `rax`.
        unsafe {
            core::arch::asm!(
                "syscall",
                inlateout("rax") nr as isize => ret,
                in("rdi") a0,
                clobber_abi("C"),
                options(nostack),
            );
        }
        ret
    }
    #[cfg(target_arch = "aarch64")]
    {
        let ret: usize;
        // SAFETY: `svc #0` follows the raven-abi convention: number in `x8`, arguments
        // in `x0..x5`, and the result in `x0`.
        unsafe {
            core::arch::asm!(
                "svc 0",
                in("x8") nr,
                in("x0") a0,
                lateout("x0") ret,
                options(nostack),
            );
        }
        ret as isize
    }
    #[cfg(target_arch = "riscv64")]
    {
        let ret: usize;
        // SAFETY: `ecall` follows the raven-abi convention: number in `a7`, arguments
        // in `a0..a5`, and the result in `a0`.
        unsafe {
            core::arch::asm!(
                "ecall",
                in("a7") nr,
                in("a0") a0,
                lateout("a0") ret,
                options(nostack),
            );
        }
        ret as isize
    }
}

/// Raw syscall with two arguments.
///
/// # Safety
///
/// See [`syscall0`].
pub unsafe fn syscall2(nr: usize, a0: usize, a1: usize) -> isize {
    #[cfg(target_arch = "x86_64")]
    {
        let ret: isize;
        // SAFETY: `syscall` follows the raven-abi convention: number in `rax`, arguments
        // in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`, and the result in `rax`.
        unsafe {
            core::arch::asm!(
                "syscall",
                inlateout("rax") nr as isize => ret,
                in("rdi") a0,
                in("rsi") a1,
                clobber_abi("C"),
                options(nostack),
            );
        }
        ret
    }
    #[cfg(target_arch = "aarch64")]
    {
        let ret: usize;
        // SAFETY: `svc #0` follows the raven-abi convention: number in `x8`, arguments
        // in `x0..x5`, and the result in `x0`.
        unsafe {
            core::arch::asm!(
                "svc 0",
                in("x8") nr,
                in("x0") a0,
                in("x1") a1,
                lateout("x0") ret,
                options(nostack),
            );
        }
        ret as isize
    }
    #[cfg(target_arch = "riscv64")]
    {
        let ret: usize;
        // SAFETY: `ecall` follows the raven-abi convention: number in `a7`, arguments
        // in `a0..a5`, and the result in `a0`.
        unsafe {
            core::arch::asm!(
                "ecall",
                in("a7") nr,
                in("a0") a0,
                in("a1") a1,
                lateout("a0") ret,
                options(nostack),
            );
        }
        ret as isize
    }
}

/// Raw syscall with three arguments.
///
/// # Safety
///
/// See [`syscall0`].
pub unsafe fn syscall3(nr: usize, a0: usize, a1: usize, a2: usize) -> isize {
    #[cfg(target_arch = "x86_64")]
    {
        let ret: isize;
        // SAFETY: `syscall` follows the raven-abi convention: number in `rax`, arguments
        // in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`, and the result in `rax`.
        unsafe {
            core::arch::asm!(
                "syscall",
                inlateout("rax") nr as isize => ret,
                in("rdi") a0,
                in("rsi") a1,
                in("rdx") a2,
                clobber_abi("C"),
                options(nostack),
            );
        }
        ret
    }
    #[cfg(target_arch = "aarch64")]
    {
        let ret: usize;
        // SAFETY: `svc #0` follows the raven-abi convention: number in `x8`, arguments
        // in `x0..x5`, and the result in `x0`.
        unsafe {
            core::arch::asm!(
                "svc 0",
                in("x8") nr,
                in("x0") a0,
                in("x1") a1,
                in("x2") a2,
                lateout("x0") ret,
                options(nostack),
            );
        }
        ret as isize
    }
    #[cfg(target_arch = "riscv64")]
    {
        let ret: usize;
        // SAFETY: `ecall` follows the raven-abi convention: number in `a7`, arguments
        // in `a0..a5`, and the result in `a0`.
        unsafe {
            core::arch::asm!(
                "ecall",
                in("a7") nr,
                in("a0") a0,
                in("a1") a1,
                in("a2") a2,
                lateout("a0") ret,
                options(nostack),
            );
        }
        ret as isize
    }
}

/// Raw syscall with four arguments.
///
/// # Safety
///
/// See [`syscall0`].
pub unsafe fn syscall4(nr: usize, a0: usize, a1: usize, a2: usize, a3: usize) -> isize {
    #[cfg(target_arch = "x86_64")]
    {
        let ret: isize;
        // SAFETY: `syscall` follows the raven-abi convention: number in `rax`, arguments
        // in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`, and the result in `rax`.
        unsafe {
            core::arch::asm!(
                "syscall",
                inlateout("rax") nr as isize => ret,
                in("rdi") a0,
                in("rsi") a1,
                in("rdx") a2,
                in("r10") a3,
                clobber_abi("C"),
                options(nostack),
            );
        }
        ret
    }
    #[cfg(target_arch = "aarch64")]
    {
        let ret: usize;
        // SAFETY: `svc #0` follows the raven-abi convention: number in `x8`, arguments
        // in `x0..x5`, and the result in `x0`.
        unsafe {
            core::arch::asm!(
                "svc 0",
                in("x8") nr,
                in("x0") a0,
                in("x1") a1,
                in("x2") a2,
                in("x3") a3,
                lateout("x0") ret,
                options(nostack),
            );
        }
        ret as isize
    }
    #[cfg(target_arch = "riscv64")]
    {
        let ret: usize;
        // SAFETY: `ecall` follows the raven-abi convention: number in `a7`, arguments
        // in `a0..a5`, and the result in `a0`.
        unsafe {
            core::arch::asm!(
                "ecall",
                in("a7") nr,
                in("a0") a0,
                in("a1") a1,
                in("a2") a2,
                in("a3") a3,
                lateout("a0") ret,
                options(nostack),
            );
        }
        ret as isize
    }
}

/// Raw syscall with five arguments.
///
/// # Safety
///
/// See [`syscall0`].
pub unsafe fn syscall5(nr: usize, a0: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> isize {
    #[cfg(target_arch = "x86_64")]
    {
        let ret: isize;
        // SAFETY: `syscall` follows the raven-abi convention: number in `rax`, arguments
        // in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`, and the result in `rax`.
        unsafe {
            core::arch::asm!(
                "syscall",
                inlateout("rax") nr as isize => ret,
                in("rdi") a0,
                in("rsi") a1,
                in("rdx") a2,
                in("r10") a3,
                in("r8") a4,
                clobber_abi("C"),
                options(nostack),
            );
        }
        ret
    }
    #[cfg(target_arch = "aarch64")]
    {
        let ret: usize;
        // SAFETY: `svc #0` follows the raven-abi convention: number in `x8`, arguments
        // in `x0..x5`, and the result in `x0`.
        unsafe {
            core::arch::asm!(
                "svc 0",
                in("x8") nr,
                in("x0") a0,
                in("x1") a1,
                in("x2") a2,
                in("x3") a3,
                in("x4") a4,
                lateout("x0") ret,
                options(nostack),
            );
        }
        ret as isize
    }
    #[cfg(target_arch = "riscv64")]
    {
        let ret: usize;
        // SAFETY: `ecall` follows the raven-abi convention: number in `a7`, arguments
        // in `a0..a5`, and the result in `a0`.
        unsafe {
            core::arch::asm!(
                "ecall",
                in("a7") nr,
                in("a0") a0,
                in("a1") a1,
                in("a2") a2,
                in("a3") a3,
                in("a4") a4,
                lateout("a0") ret,
                options(nostack),
            );
        }
        ret as isize
    }
}

/// Raw syscall with six arguments.
///
/// # Safety
///
/// See [`syscall0`].
pub unsafe fn syscall6(
    nr: usize,
    a0: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
) -> isize {
    #[cfg(target_arch = "x86_64")]
    {
        let ret: isize;
        // SAFETY: `syscall` follows the raven-abi convention: number in `rax`, arguments
        // in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`, and the result in `rax`.
        unsafe {
            core::arch::asm!(
                "syscall",
                inlateout("rax") nr as isize => ret,
                in("rdi") a0,
                in("rsi") a1,
                in("rdx") a2,
                in("r10") a3,
                in("r8") a4,
                in("r9") a5,
                clobber_abi("C"),
                options(nostack),
            );
        }
        ret
    }
    #[cfg(target_arch = "aarch64")]
    {
        let ret: usize;
        // SAFETY: `svc #0` follows the raven-abi convention: number in `x8`, arguments
        // in `x0..x5`, and the result in `x0`.
        unsafe {
            core::arch::asm!(
                "svc 0",
                in("x8") nr,
                in("x0") a0,
                in("x1") a1,
                in("x2") a2,
                in("x3") a3,
                in("x4") a4,
                in("x5") a5,
                lateout("x0") ret,
                options(nostack),
            );
        }
        ret as isize
    }
    #[cfg(target_arch = "riscv64")]
    {
        let ret: usize;
        // SAFETY: `ecall` follows the raven-abi convention: number in `a7`, arguments
        // in `a0..a5`, and the result in `a0`.
        unsafe {
            core::arch::asm!(
                "ecall",
                in("a7") nr,
                in("a0") a0,
                in("a1") a1,
                in("a2") a2,
                in("a3") a3,
                in("a4") a4,
                in("a5") a5,
                lateout("a0") ret,
                options(nostack),
            );
        }
        ret as isize
    }
}

fn checked(value: isize) -> Result<usize, Errno> {
    Errno::from_ret(value)
}

/// Terminate the calling process.
pub fn exit(code: i32) -> ! {
    // SAFETY: EXIT takes only the scalar exit code and never returns.
    unsafe {
        let _ = syscall1(Syscall::EXIT as usize, code as usize);
    }
    loop {
        core::hint::spin_loop();
    }
}

/// Write bytes to the debug console.
///
/// Explicit interactive/emergency destination; routine diagnostics use [`log_write`].
pub fn debug_write(bytes: &[u8]) -> Result<usize, Errno> {
    // SAFETY: DEBUG_WRITE reads `bytes.len()` bytes from the slice's valid pointer.
    checked(unsafe {
        syscall2(
            Syscall::DEBUG_WRITE as usize,
            bytes.as_ptr() as usize,
            bytes.len(),
        )
    })
}

/// Query the active linear framebuffer geometry, if the platform has one.
pub fn fb_info() -> Result<raven_abi::fb::FbInfo, Errno> {
    let mut info = raven_abi::fb::FbInfo::default();
    // SAFETY: FB_INFO writes one FbInfo into the valid `&mut info` pointer.
    checked(unsafe {
        syscall1(
            raven_abi::syscall::FB_INFO,
            &mut info as *mut raven_abi::fb::FbInfo as usize,
        )
    })?;
    Ok(info)
}

/// Read the kernel console's selected text grid and usable pixel dimensions.
pub fn fb_console_size() -> Result<raven_abi::fb::ConsoleSize, Errno> {
    let mut size = raven_abi::fb::ConsoleSize::default();
    // SAFETY: FB_CONSOLE_SIZE writes exactly one live ConsoleSize.
    checked(unsafe {
        syscall1(
            raven_abi::syscall::FB_CONSOLE_SIZE,
            size.as_mut_ptr() as usize,
        )
    })?;
    Ok(size)
}

/// Append one bounded record to native system logging, including before logd exists.
pub fn log_write(bytes: &[u8]) -> Result<usize, Errno> {
    // SAFETY: SYSTEM_LOG op 0 reads exactly the live slice.
    checked(unsafe {
        syscall3(
            raven_abi::syscall::SYSTEM_LOG,
            0,
            bytes.as_ptr() as usize,
            bytes.len(),
        )
    })
}

/// Atomically finish boot presentation before starting getty (PID 1 only).
pub fn log_finish_boot() -> Result<(), Errno> {
    // SAFETY: SYSTEM_LOG op 1 has no pointer arguments.
    checked(unsafe { syscall1(raven_abi::syscall::SYSTEM_LOG, 1) }).map(|_| ())
}

/// Wait for a change to the native ring since the previous generation.
/// Pass zero initially. Requires effective uid 0.
pub fn log_wait(previous: usize) -> Result<usize, Errno> {
    // SAFETY: SYSTEM_LOG op 3 has no pointer arguments.
    checked(unsafe { syscall2(raven_abi::syscall::SYSTEM_LOG, 3, previous) })
}

/// Read retained system records for logd; requires effective uid 0.
pub fn log_read(
    cursor: u64,
    buffer: &mut [u8],
    info: &mut raven_abi::types::klog::KlogInfo,
) -> Result<usize, Errno> {
    // SAFETY: both writable ranges remain live for the complete call.
    checked(unsafe {
        syscall5(
            raven_abi::syscall::SYSTEM_LOG,
            2,
            cursor as usize,
            buffer.as_mut_ptr() as usize,
            buffer.len(),
            info as *mut _ as usize,
        )
    })
}

/// Read bytes typed on the debug console.
///
/// Blocks until at least one byte is available or `timeout_ns` expires (`0` waits forever).
/// Returns the number of bytes stored (at most `buffer.len()`); `Ok(0)` means the timeout
/// expired before any input arrived.
pub fn debug_read(buffer: &mut [u8], timeout_ns: u64) -> Result<usize, Errno> {
    // SAFETY: DEBUG_READ writes at most `buffer.len()` bytes into the slice's valid pointer and
    // the kernel validates that user range before touching it.
    checked(unsafe {
        syscall3(
            Syscall::DEBUG_READ as usize,
            buffer.as_mut_ptr() as usize,
            buffer.len(),
            timeout_ns as usize,
        )
    })
}

/// Read the system identification record.
pub fn uname() -> Result<Uname, Errno> {
    let mut uname = Uname::zeroed();
    // SAFETY: UNAME writes one `Uname` into the valid `&mut uname` pointer.
    checked(unsafe { syscall1(Syscall::UNAME as usize, &mut uname as *mut Uname as usize) })?;
    Ok(uname)
}

/// Read a clock (`clock::REALTIME` or `clock::MONOTONIC`).
pub fn clock_get(clock_id: u32) -> Result<Timespec, Errno> {
    let mut timespec = Timespec::default();
    // SAFETY: CLOCK_GET writes one `Timespec` into the valid `&mut timespec` pointer.
    checked(unsafe {
        syscall2(
            Syscall::CLOCK_GET as usize,
            clock_id as usize,
            &mut timespec as *mut Timespec as usize,
        )
    })?;
    Ok(timespec)
}

/// Read or adjust the realtime phase slew and frequency correction.
///
/// `adjust` is copied in and the old values are written back before this
/// returns. A zero `flags` value queries without requiring privilege.
pub fn clock_adjust(adjust: &mut clock::Adjust) -> Result<(), Errno> {
    // SAFETY: CLOCK_ADJUST copies exactly one `Adjust` in and out of this live record.
    checked(unsafe {
        syscall1(
            raven_abi::syscall::CLOCK_ADJUST,
            adjust as *mut clock::Adjust as usize,
        )
    })?;
    Ok(())
}

/// Yield the CPU to another runnable thread.
pub fn yield_now() {
    // SAFETY: YIELD takes no arguments and only yields the CPU.
    unsafe {
        let _ = syscall0(Syscall::YIELD as usize);
    }
}

/// Sleep for at least `ns` nanoseconds.
pub fn nanosleep(ns: u64) -> Result<(), Errno> {
    // SAFETY: NANOSLEEP takes only the scalar nanosecond duration.
    checked(unsafe { syscall1(Syscall::NANOSLEEP as usize, ns as usize) })?;
    Ok(())
}

/// Wait on a futex word.
pub fn futex_wait(
    address: &AtomicU32,
    expected: u32,
    timeout_ns: Option<u64>,
) -> Result<(), Errno> {
    // SAFETY: FUTEX with WAIT reads the `AtomicU32` behind the valid `address` reference.
    checked(unsafe {
        syscall4(
            Syscall::FUTEX as usize,
            address.as_ptr() as usize,
            futex::WAIT as usize,
            expected as usize,
            timeout_ns.unwrap_or(0) as usize,
        )
    })?;
    Ok(())
}

/// Wake up to `count` futex waiters.
pub fn futex_wake(address: &AtomicU32, count: u32) -> Result<usize, Errno> {
    // SAFETY: FUTEX with WAKE reads the `AtomicU32` behind the valid `address` reference.
    checked(unsafe {
        syscall3(
            Syscall::FUTEX as usize,
            address.as_ptr() as usize,
            futex::WAKE as usize,
            count as usize,
        )
    })
}

/// Close a handle.
pub fn handle_close(handle: Handle) -> Result<(), Errno> {
    // SAFETY: HANDLE_CLOSE takes a scalar handle value.
    checked(unsafe { syscall1(Syscall::HANDLE_CLOSE as usize, handle.0 as usize) })?;
    Ok(())
}

/// Terminate `process` and all its threads; requires `Rights::SIGNAL` on the handle.
pub fn proc_terminate(process: Handle, code: i32) -> Result<(), Errno> {
    // SAFETY: PROC_TERMINATE takes scalar arguments only; the kernel validates the handle, the
    // destination process, the SIGNAL right and the target state (C16).
    checked(unsafe {
        syscall2(
            Syscall::PROC_TERMINATE as usize,
            process.0 as usize,
            code as usize,
        )
    })
    .map(|_| ())
}

/// Raw `proc_fork(src, flags) -> child handle` selector.
///
/// The child has no thread until `THREAD_CREATE`; the caller receives a process handle.
pub const PROC_FORK: usize = 0x39;

/// Clone `source` into a child process and return its handle.
pub fn proc_fork(source: Handle) -> Result<Handle, Errno> {
    // SAFETY: PROC_FORK takes scalar arguments only; v1 accepts zero flags.
    handle_from_ret(unsafe { syscall2(PROC_FORK, source.0 as usize, 0) })
}

/// Block until `process` exits and return its raw exit code; requires a process handle.
pub fn proc_wait(process: Handle) -> Result<i32, Errno> {
    let mut code = 0i32;
    // SAFETY: PROC_WAIT takes a process handle and a writable i32 owned by the caller.
    checked(unsafe {
        syscall2(
            Syscall::PROC_WAIT as usize,
            process.0 as usize,
            &mut code as *mut i32 as usize,
        )
    })?;
    Ok(code)
}

/// Duplicate a handle with an intersected rights mask.
pub fn handle_dup(handle: Handle, rights: Rights) -> Result<Handle, Errno> {
    // SAFETY: HANDLE_DUP takes a scalar handle and rights mask.
    let value = checked(unsafe {
        syscall2(
            Syscall::HANDLE_DUP as usize,
            handle.0 as usize,
            rights.bits() as usize,
        )
    })?;
    u32::try_from(value).map(Handle).map_err(|_| Errno::EINVAL)
}

/// Map a read-only MMIO or boot-blob handle for the process lifetime.
///
/// This is the safe counterpart of `MAP` for the read-only device windows used by `pcid`; the
/// returned slice must not outlive the mapping, which is never unmapped.
pub fn map_mmio(handle: Handle, len: usize) -> Result<&'static [u8], Errno> {
    // SAFETY: MAP takes scalar arguments; the kernel validates the handle, its MAP right, the
    // fixed user range and the mapping length.
    let address = checked(unsafe {
        syscall6(
            Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            handle.0 as usize,
            0,
            0,
            len,
            map::pack(prot::READ, 0),
        )
    })?;
    // SAFETY: MAP created a read-only mapping of `len` bytes for the process lifetime; this
    // wrapper never unmaps it and the caller only reads device/ACPI bytes through the slice.
    Ok(unsafe { core::slice::from_raw_parts(address as *const u8, len) })
}

/// Map a writable device window for the process lifetime.
///
/// This is the `MAP` counterpart for registers a driver has to program (`B13a`): every access must
/// go through `raven_driver::MmioRegion`, which performs one volatile access of the right width
/// per read or write and bounds-checks the offset. The mapping itself is never unmapped.
pub fn map_mmio_mut(handle: Handle, len: usize) -> Result<&'static mut [u8], Errno> {
    map_writable_window(handle, len, false)
}

/// Map a shared producer/consumer ring. Ordinary memory objects need
/// MAP_SHARED on both ends to avoid private copies on the first write.
/// Access slots only while owned under the ring publication protocol.
pub fn map_shared_ring(handle: Handle, len: usize) -> Result<&'static mut [u8], Errno> {
    map_writable_window(handle, len, true)
}

fn map_writable_window(
    handle: Handle,
    len: usize,
    shared: bool,
) -> Result<&'static mut [u8], Errno> {
    let address = map_object(handle, 0, len, prot::READ | prot::WRITE, shared)?;
    // SAFETY: MAP created a fresh writable mapping covering `len` bytes.
    // This is the only slice created for that virtual address range.
    Ok(unsafe { core::slice::from_raw_parts_mut(address as *mut u8, len) })
}

/// Read a boot-time blob through the root device capability.
pub fn boot_blob(root: Handle, kind: u32) -> Result<Handle, Errno> {
    // SAFETY: BOOT_BLOB takes scalar arguments; the kernel validates the root capability.
    handle_from_ret(unsafe {
        syscall2(Syscall::BOOT_BLOB as usize, root.0 as usize, kind as usize)
    })
}

/// Create an MMIO region through the root device capability.
pub fn mmio_create(root: Handle, phys: u64, len: usize, attrs: u32) -> Result<Handle, Errno> {
    // SAFETY: MMIO_CREATE takes scalar arguments; the kernel validates the range and root right.
    handle_from_ret(unsafe {
        syscall6(
            Syscall::MMIO_CREATE as usize,
            root.0 as usize,
            phys as usize,
            len,
            attrs as usize,
            0,
            0,
        )
    })
}

/// Allocate a device-visible DMA buffer through the root device capability.
pub fn dma_alloc(
    root: Handle,
    len: usize,
    align: usize,
    mask_bits: u32,
    flags: u32,
) -> Result<Handle, Errno> {
    // SAFETY: DMA_ALLOC takes scalar arguments; the kernel validates the budget and root right.
    handle_from_ret(unsafe {
        syscall6(
            Syscall::DMA_ALLOC as usize,
            root.0 as usize,
            len,
            align,
            mask_bits as usize,
            flags as usize,
            0,
        )
    })
}

/// DMA buffer information.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DmaInfo {
    /// Device-visible bus address.
    pub bus_addr: u64,
    /// Buffer length in bytes.
    pub len: u64,
    /// DMA flags: one isolation class plus [`DMA_INFO_SYNC_REQUIRED`] for a cached buffer.
    pub flags: u32,
    /// Reserved padding.
    pub pad: u32,
}

/// Read the DMA information record for `buffer`.
pub fn dma_info(buffer: Handle) -> Result<DmaInfo, Errno> {
    let mut info = DmaInfo::default();
    // SAFETY: DMA_INFO writes one `DmaInfo` into the valid stack record.
    checked(unsafe {
        syscall2(
            Syscall::DMA_INFO as usize,
            buffer.0 as usize,
            (&mut info as *mut DmaInfo) as usize,
        )
    })?;
    Ok(info)
}

/// Validate a `DMA_SYNC` operation before entering the kernel.
fn dma_sync_operation(op: u32) -> Result<(), Errno> {
    match op {
        raven_abi::syscall::DMA_SYNC_TO_DEVICE
        | raven_abi::syscall::DMA_SYNC_FROM_DEVICE
        | raven_abi::syscall::DMA_SYNC_BIDIRECTIONAL => Ok(()),
        _ => Err(Errno::EOPNOTSUPP),
    }
}

/// Synchronise a cached DMA buffer at an explicit boundary (contract C22, raw `0x77`).
///
/// `offset` and `len` are a byte range inside the buffer. `op` is one of
/// [`raven_abi::syscall::DMA_SYNC_TO_DEVICE`], [`raven_abi::syscall::DMA_SYNC_FROM_DEVICE`] or
/// [`raven_abi::syscall::DMA_SYNC_BIDIRECTIONAL`]; any other value is `EOPNOTSUPP`.
pub fn dma_sync(buffer: Handle, offset: u64, len: u64, op: u32) -> Result<(), Errno> {
    dma_sync_operation(op)?;
    // SAFETY: DMA_SYNC takes scalar arguments; the kernel validates the handle and range.
    checked(unsafe {
        syscall4(
            raven_abi::syscall::DMA_SYNC,
            buffer.0 as usize,
            offset as usize,
            len as usize,
            op as usize,
        )
    })?;
    Ok(())
}

/// `DMA_ALLOC` flag: map the buffer uncached instead of the cached default.
pub const DMA_FLAG_NON_CACHEABLE: u32 = raven_abi::syscall::DMA_FLAG_NON_CACHEABLE;
/// `DMA_ALLOC` flag: fail with `ENOTSUP` unless the device's DMA domain is protected.
pub const DMA_FLAG_REQUIRE_ISOLATED: u32 = raven_abi::syscall::DMA_FLAG_REQUIRE_ISOLATED;
/// `DmaInfo.flags`: the device DMA domain is not isolated.
pub const DMA_INFO_UNPROTECTED: u32 = raven_abi::syscall::DMA_INFO_UNPROTECTED;
/// `DmaInfo.flags`: the hardware enforces the device DMA domain with an IOMMU.
pub const DMA_INFO_ISOLATED: u32 = raven_abi::syscall::DMA_INFO_ISOLATED;
/// `DmaInfo.flags`: the cached buffer must be bracketed by [`dma_sync`].
pub const DMA_INFO_SYNC_REQUIRED: u32 = raven_abi::syscall::DMA_INFO_SYNC_REQUIRED;
/// Legacy IOAPIC interrupt source.
pub const IRQ_LEGACY: u32 = 1;
/// MSI interrupt source.
pub const IRQ_MSI: u32 = 2;
/// MSI-X interrupt source.
pub const IRQ_MSIX: u32 = 3;

/// MSI/MSI-X message filled by [`irq_create`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IrqInfo {
    /// Allocated vector.
    pub vector: u32,
    /// Message address low dword.
    pub address_lo: u32,
    /// Message address high dword.
    pub address_hi: u32,
    /// Message data.
    pub data: u32,
}

/// Create an interrupt source through the root device capability.
///
/// `info` is required for MSI/MSI-X and ignored for legacy sources.
pub fn irq_create(
    root: Handle,
    kind: u32,
    number: u32,
    info: Option<&mut IrqInfo>,
) -> Result<Handle, Errno> {
    let pointer = match info {
        Some(info) => (info as *mut IrqInfo) as usize,
        None => 0,
    };
    // SAFETY: IRQ_CREATE takes scalar arguments and an optional writable IrqInfo record.
    handle_from_ret(unsafe {
        syscall6(
            Syscall::IRQ_CREATE as usize,
            root.0 as usize,
            kind as usize,
            number as usize,
            pointer,
            0,
            0,
        )
    })
}

/// Wait for an interrupt; returns the accumulated firing count (0 on timeout).
pub fn irq_wait(irq: Handle, timeout_ns: u64) -> Result<usize, Errno> {
    // SAFETY: IRQ_WAIT takes a scalar handle and timeout.
    checked(unsafe {
        syscall2(
            Syscall::IRQ_WAIT as usize,
            irq.0 as usize,
            timeout_ns as usize,
        )
    })
}

/// Re-arm a level-triggered interrupt after handling it.
pub fn irq_ack(irq: Handle) -> Result<(), Errno> {
    // SAFETY: IRQ_ACK takes a scalar handle value.
    checked(unsafe { syscall1(Syscall::IRQ_ACK as usize, irq.0 as usize) })?;
    Ok(())
}

fn handle_from_ret(value: isize) -> Result<Handle, Errno> {
    let value = Errno::from_ret(value)?;
    u32::try_from(value).map(Handle).map_err(|_| Errno::EINVAL)
}

/// Register a scheme name for the calling process.
pub fn scheme_register(name: &str) -> Result<(), Errno> {
    // SAFETY: SCHEME_REGISTER reads `name.len()` bytes and takes the scalar self-process handle.
    checked(unsafe {
        syscall3(
            Syscall::SCHEME_REGISTER as usize,
            name.as_ptr() as usize,
            name.len(),
            Handle::SELF_PROC.0 as usize,
        )
    })
    .map(|_| ())
}

/// The creation mode a mode-less caller supplies for a create.
///
/// This entry has no mode argument, so a create through it is the documented legacy `0666`
/// request. The kernel forwards the mode it is given; never substitutes one, so an explicit
/// `0000` from a caller that has a mode argument stays zero.
const CREATE_MODE_DEFAULT: u32 = 0o666;

/// Open a scheme path with S11 open flags.
pub fn open(path: &str, flags: u32) -> Result<Handle, Errno> {
    // SAFETY: OPEN reads `path.len()` bytes and takes scalar flags and mode.
    handle_from_ret(unsafe {
        syscall4(
            Syscall::OPEN as usize,
            path.as_ptr() as usize,
            path.len(),
            flags as usize,
            CREATE_MODE_DEFAULT as usize,
        )
    })
}

/// Read from a scheme file.
pub fn read(handle: Handle, buffer: &mut [u8]) -> Result<usize, Errno> {
    // SAFETY: READ writes at most `buffer.len()` bytes into the valid buffer.
    checked(unsafe {
        syscall3(
            Syscall::READ as usize,
            handle.0 as usize,
            buffer.as_mut_ptr() as usize,
            buffer.len(),
        )
    })
}

/// Write to a scheme file.
pub fn write(handle: Handle, buffer: &[u8]) -> Result<usize, Errno> {
    // SAFETY: WRITE reads `buffer.len()` bytes from the valid buffer.
    checked(unsafe {
        syscall3(
            Syscall::WRITE as usize,
            handle.0 as usize,
            buffer.as_ptr() as usize,
            buffer.len(),
        )
    })
}

/// Close a scheme file.
pub fn close(handle: Handle) -> Result<(), Errno> {
    // SAFETY: CLOSE takes a scalar scheme-file handle.
    checked(unsafe { syscall1(Syscall::CLOSE as usize, handle.0 as usize) }).map(|_| ())
}

/// Duplicate a scheme file with a rights mask.
pub fn dup(handle: Handle, rights: u32) -> Result<Handle, Errno> {
    // SAFETY: DUP takes a scalar handle and rights mask.
    handle_from_ret(unsafe { syscall2(Syscall::DUP as usize, handle.0 as usize, rights as usize) })
}

/// The kernel-assigned provider instance for a scheme file or server handle.
pub fn scheme_info(handle: Handle) -> Result<u64, Errno> {
    // SAFETY: SCHEME_INFO takes the scalar handle and no pointer.
    checked(unsafe { syscall2(Syscall::SCHEME_INFO as usize, handle.0 as usize, 0) })
        .map(|value| value as u64)
}

/// Read the 64-byte `FSTAT` record into `out`.
pub fn fstat(handle: Handle, out: &mut [u8; 64]) -> Result<(), Errno> {
    // SAFETY: FSTAT writes at most 64 bytes into the valid output record.
    checked(unsafe {
        syscall3(
            Syscall::FSTAT as usize,
            handle.0 as usize,
            out.as_mut_ptr() as usize,
            out.len(),
        )
    })
    .map(|_| ())
}

/// Send a typed `CALL` request with a response buffer.
pub fn call(handle: Handle, request: &[u8], response: &mut [u8]) -> Result<usize, Errno> {
    // SAFETY: CALL reads the request slice and writes at most `response.len()` bytes.
    checked(unsafe {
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

/// Receive one request packet and return the server-side request handle.
pub fn recv(packet: &mut [u8]) -> Result<Handle, Errno> {
    // SAFETY: RECV writes one packet into the valid packet buffer.
    handle_from_ret(unsafe {
        syscall2(
            Syscall::RECV as usize,
            packet.as_mut_ptr() as usize,
            packet.len(),
        )
    })
}

/// Send one response packet for a server-side request handle.
pub fn send(request: Handle, packet: &[u8]) -> Result<(), Errno> {
    // SAFETY: SEND reads one encoded packet from the valid slice.
    checked(unsafe {
        syscall3(
            Syscall::SEND as usize,
            request.0 as usize,
            packet.as_ptr() as usize,
            packet.len(),
        )
    })
    .map(|_| ())
}

/// Create a thread in `process` at `entry` with `stack_top` and one argument.
pub fn thread_create(
    process: Handle,
    entry: usize,
    stack_top: usize,
    arg: usize,
) -> Result<Handle, Errno> {
    // SAFETY: THREAD_CREATE takes scalar addresses; the kernel validates the entry and stack VMAs.
    handle_from_ret(unsafe {
        syscall5(
            Syscall::THREAD_CREATE as usize,
            process.0 as usize,
            entry,
            stack_top,
            arg,
            0,
        )
    })
}

/// The extended `THREAD_CREATE` payload (`raven_abi::syscall::ThreadCreateEx`).
#[repr(C)]
#[derive(Clone, Copy)]
struct ThreadCreateEx {
    /// User TLS base; zero leaves it unset.
    tp: usize,
    /// Caller address for the new tid; zero skips the write.
    tid_out: usize,
    /// New thread's clear-on-exit word; the kernel writes zero when `THREAD_EXIT` runs.
    clear_tid_addr: usize,
}

/// Create a thread whose exit publishes `clear_tid_addr = 0` **from kernel mode**.
///
/// The kernel clears and wakes the word in `THREAD_EXIT` before switching away, so a joiner that
/// observes zero knows the exiting thread has already entered the kernel and will never use its
/// user stack again. That is the ordering `join` needs before it unmaps the stack.
pub fn thread_create_ex(
    process: Handle,
    entry: usize,
    stack_top: usize,
    arg: usize,
    clear_tid_addr: usize,
) -> Result<Handle, Errno> {
    let extended = ThreadCreateEx {
        tp: 0,
        tid_out: 0,
        clear_tid_addr,
    };
    // SAFETY: the payload is live and correctly aligned for the duration of the call; the kernel
    // validates the entry, stack and clear-word VMAs. The remaining arguments are scalars.
    handle_from_ret(unsafe {
        syscall6(
            Syscall::THREAD_CREATE as usize,
            process.0 as usize,
            entry,
            stack_top,
            arg,
            raven_abi::syscall::THREAD_CREATE_EX,
            &extended as *const ThreadCreateEx as usize,
        )
    })
}

/// Terminate the calling thread (and process if it is the last thread).
pub fn thread_exit(code: i32) -> ! {
    // SAFETY: THREAD_EXIT takes only the scalar exit code and never returns.
    unsafe {
        let _ = syscall1(Syscall::THREAD_EXIT as usize, code as usize);
    }
    loop {
        core::hint::spin_loop();
    }
}

/// Create an anonymous memory object.
pub fn memobj_create(len: usize) -> Result<Handle, Errno> {
    // SAFETY: MEMOBJ_CREATE takes scalar arguments only; zero flags request a plain object.
    handle_from_ret(unsafe { syscall2(Syscall::MEMOBJ_CREATE as usize, len, 0) })
}

/// Create a pager-backed memory object; the caller becomes its pager.
pub fn memobj_create_pager(len: usize) -> Result<Handle, Errno> {
    // SAFETY: MEMOBJ_CREATE takes scalar arguments only.
    handle_from_ret(unsafe { syscall2(Syscall::MEMOBJ_CREATE as usize, len, memobj::PAGER) })
}

/// Raw pager release-descriptor selector (reserved `0x100..` pager range).
///
/// This is not a `raven-abi` `Syscall` variant; the kernel dispatches it before the enum.
pub const PAGER_DESCRIBE: usize = 0x103;

/// The exact provider lease the kernel releases at a pager object's last client reference.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PagerRelease {
    /// Registered provider instance.
    pub provider: u64,
    /// Provider-local inode.
    pub ino: u64,
    /// Nonzero incarnation.
    pub incarnation: u64,
    /// Live backing identity.
    pub backing: u64,
    /// Published content sequence.
    pub seq: u64,
    /// Exact lease token.
    pub token: u64,
}

/// Attach the release descriptor to a pager object owned by the caller.
pub fn pager_describe(object: Handle, release: &PagerRelease) -> Result<(), Errno> {
    // SAFETY: the kernel copies exactly `size_of::<PagerRelease>()` bytes from the live record.
    checked(unsafe {
        syscall3(
            PAGER_DESCRIBE,
            object.0 as usize,
            release as *const PagerRelease as usize,
            core::mem::size_of::<PagerRelease>(),
        )
    })
    .map(|_| ())
}

/// Supply one page to a pager-backed object owned by the caller.
pub fn pager_supply(object: Handle, offset: usize, data: &[u8]) -> Result<(), Errno> {
    // SAFETY: PAGER_SUPPLY reads `data.len()` bytes from the valid slice.
    checked(unsafe {
        syscall4(
            Syscall::PAGER_SUPPLY as usize,
            object.0 as usize,
            offset,
            data.as_ptr() as usize,
            data.len(),
        )
    })
    .map(|_| ())
}

/// Map a memory object into the calling process at a kernel-chosen address.
pub fn map_object(
    object: Handle,
    offset: usize,
    len: usize,
    protection: usize,
    shared: bool,
) -> Result<usize, Errno> {
    // SAFETY: MAP takes scalar arguments only; the kernel validates the handle and range.
    checked(unsafe {
        syscall6(
            Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            object.0 as usize,
            offset,
            0,
            len,
            map::pack(protection, if shared { map::SHARED } else { 0 }),
        )
    })
}

/// Install a signal disposition through the C19 raw `SIGACTION` request.
pub fn sigaction(signo: u32, action: &raven_abi::signal::SigAction) -> Result<(), Errno> {
    // SAFETY: SIGACTION copies exactly the 40-byte request behind the valid reference.
    checked(unsafe {
        syscall3(
            raven_abi::syscall::SIGACTION,
            signo as usize,
            action as *const raven_abi::signal::SigAction as usize,
            0,
        )
    })
    .map(|_| ())
}

/// Read `si_code` from the C19 `siginfo_t` address a signal handler receives.
///
/// The address is the second handler argument. Zero returns zero; a non-zero address is the
/// kernel's live siginfo record, whose `si_code` is the little-endian i32 at byte offset 8.
pub fn siginfo_code(info: usize) -> i32 {
    if info == 0 {
        return 0;
    }
    // SAFETY: the kernel passes the live C19 siginfo record as the handler's second argument.
    unsafe { core::ptr::read_unaligned((info.saturating_add(8)) as *const i32) }
}

/// Change the protection of a mapping the caller owns.
pub fn protect(
    process: Handle,
    address: usize,
    len: usize,
    protection: usize,
) -> Result<(), Errno> {
    // SAFETY: PROTECT takes scalar arguments only; the kernel validates the range and ceiling.
    checked(unsafe {
        syscall4(
            Syscall::PROTECT as usize,
            process.0 as usize,
            address,
            len,
            protection,
        )
    })
    .map(|_| ())
}

/// Copy bytes out of a mapping the caller owns.
///
/// The caller must pass an address inside a readable mapping of at least `out.len()` bytes.
pub fn copy_from_mapping(address: usize, out: &mut [u8]) {
    // SAFETY: the caller guarantees that `address` is readable for `out.len()` bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(address as *const u8, out.as_mut_ptr(), out.len());
    }
}

/// Copy bytes into a writable mapping the caller owns.
///
/// The caller must pass an address inside a writable mapping of at least `bytes.len()` bytes.
pub fn copy_to_mapping(address: usize, bytes: &[u8]) {
    // SAFETY: the caller guarantees that `address` is writable for `bytes.len()` bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), address as *mut u8, bytes.len());
    }
}

/// Map a memory object into `process` with explicit protection and map flags.
pub fn map_object_in(
    process: Handle,
    object: Handle,
    offset: usize,
    address: usize,
    len: usize,
    protection: usize,
    map_flags: usize,
) -> Result<usize, Errno> {
    // SAFETY: MAP takes scalar arguments only; the kernel validates the handle and range.
    checked(unsafe {
        syscall6(
            Syscall::MAP as usize,
            process.0 as usize,
            object.0 as usize,
            offset,
            address,
            len,
            map::pack(protection, map_flags),
        )
    })
}

/// Flush dirty pager-backed pages in `[address, address + len)`.
pub fn msync(process: Handle, address: usize, len: usize, flags: usize) -> Result<(), Errno> {
    // SAFETY: MSYNC takes scalar arguments only; the kernel validates the range and flags.
    checked(unsafe {
        syscall4(
            raven_abi::syscall::MSYNC,
            process.0 as usize,
            address,
            len,
            flags,
        )
    })
    .map(|_| ())
}

/// Map anonymous read/write memory and return its base address.
pub fn map_anonymous(len: usize) -> Result<usize, Errno> {
    // SAFETY: MAP takes scalar arguments only; the kernel validates the length and flags.
    checked(unsafe {
        syscall6(
            Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            Handle::NONE.0 as usize,
            0,
            0,
            len,
            map::pack(prot::READ | prot::WRITE, 0),
        )
    })
}

/// Unmap a range in `process`.
pub fn unmap(process: Handle, address: usize, len: usize) -> Result<(), Errno> {
    // SAFETY: UNMAP takes scalar arguments only; the kernel validates the range.
    checked(unsafe { syscall3(Syscall::UNMAP as usize, process.0 as usize, address, len) })
        .map(|_| ())
}

/// Fixed user window where [`map_initfs`] maps the boot archive.
///
/// The value is the one the S11 fixture uses: above the normal program load address and below
/// the stack at the top of the user range.
const INITFS_WINDOW: usize = 0x1000_0000;
/// `MAP`/`UNMAP` granularity.
const PAGE_SIZE: usize = 4096;
/// End of the canonical user window; ABI v1 uses the same split on every architecture.
const USER_END: usize = 0x0000_7FFF_FFFF_F000;
/// Offset of the little-endian C7 `total_size` field in the initfs header.
const INITFS_TOTAL_SIZE_OFFSET: usize = 40;
/// Length of the C7 archive magic.
const INITFS_MAGIC: &[u8] = b"RAVENFS1";

const _: () = {
    assert!(INITFS_WINDOW.is_multiple_of(PAGE_SIZE));
    assert!(INITFS_WINDOW > PAGE_SIZE);
    assert!(INITFS_WINDOW < USER_END);
};

/// Cached `(address, length)` of the initfs mapping; `None` before the first call.
static INITFS_IMAGE: Mutex<Option<(usize, usize)>> = Mutex::new(None);
/// Cached `(address, length)` of the verified metadata-only initfs mapping.
#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
static INITFS_METADATA: Mutex<Option<(usize, usize)>> = Mutex::new(None);

/// Map the boot initfs (`Handle::INITFS`) read-only into the calling process.
///
/// The archive is mapped at the fixed [`INITFS_WINDOW`] address for the process lifetime; repeated
/// calls return the same slice. The first page is checked for the C7 magic and a page-aligned
/// `total_size` that fits the user window. The slice is not a validated archive: pass it to
/// `raven_initfs::Initfs::parse` before reading entries, or use [`map_initfs_verified`] for a
/// typed strictly validated view.
pub fn map_initfs() -> Result<&'static [u8], Errno> {
    let mut cached = INITFS_IMAGE.lock();
    if let Some((address, length)) = *cached {
        // SAFETY: `address` is the fixed initfs window mapped read-only for `length` bytes by a
        // previous successful call; that mapping is never unmapped and outlives this slice.
        return Ok(unsafe { core::slice::from_raw_parts(address as *const u8, length) });
    }

    let probe = map_initfs_window(PAGE_SIZE)?;
    let total = {
        // SAFETY: `probe` is a one-page read-only initfs mapping created immediately above.
        let header = unsafe { core::slice::from_raw_parts(probe as *const u8, PAGE_SIZE) };
        match initfs_total_size(header) {
            Ok(total) => total,
            Err(error) => {
                let _ = unmap(Handle::SELF_PROC, probe, PAGE_SIZE);
                return Err(error);
            }
        }
    };
    unmap(Handle::SELF_PROC, probe, PAGE_SIZE)?;
    let image = map_initfs_window(total)?;
    *cached = Some((image, total));
    // SAFETY: `image` is the fixed initfs window mapped read-only for `total` bytes; the mapping
    // is never unmapped and stays valid for the process lifetime.
    Ok(unsafe { core::slice::from_raw_parts(image as *const u8, total) })
}

/// Map and strictly validate the boot initfs, returning the verified view.
///
/// A malformed image or a failed loader handoff returns `EINVAL`; untrusted bytes never become
/// a verified archive. The mapping is the same process-lifetime window as [`map_initfs`], and
/// lookups on the returned witness do not rescan payloads.
#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
pub fn map_initfs_verified() -> Result<raven_initfs::VerifiedInitfs<'static>, Errno> {
    let image = map_initfs()?;
    raven_initfs::VerifiedInitfs::parse(image).map_err(|_| Errno::EINVAL)
}

/// Map only the verified initfs metadata and return its view.
///
/// The kernel strictly validates the complete boot image before `/init`, so the metadata prefix
/// is trusted without a userland CRC pass. This view exposes paths and payload ranges; a consumer
/// reads file bytes through [`with_initfs_subrange`], which the kernel accepts only inside the
/// validated archive. The mapping is process-lifetime and distinct from the full-archive
/// [`map_initfs`] window, so both APIs can coexist.
#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
pub fn map_initfs_metadata() -> Result<raven_initfs::Initfs<'static>, Errno> {
    let mut cached = INITFS_METADATA.lock();
    if let Some((address, length)) = *cached {
        // SAFETY: `address` is the fixed metadata mapping created by a previous successful call;
        // that mapping is never unmapped and outlives this view.
        let image = unsafe { core::slice::from_raw_parts(address as *const u8, length) };
        return raven_initfs::Initfs::parse_metadata(image).map_err(|_| Errno::EINVAL);
    }

    let probe = map_initfs_subrange(0, PAGE_SIZE, prot::READ)?;
    let metadata_len = {
        // SAFETY: `probe` is a one-page read-only initfs mapping created immediately above.
        let header = unsafe { core::slice::from_raw_parts(probe as *const u8, PAGE_SIZE) };
        match raven_initfs::Initfs::metadata_len(header) {
            Ok(length) => length,
            Err(_) => {
                let _ = unmap(Handle::SELF_PROC, probe, PAGE_SIZE);
                return Err(Errno::EINVAL);
            }
        }
    };
    unmap(Handle::SELF_PROC, probe, PAGE_SIZE)?;
    let length = metadata_len
        .checked_add(PAGE_SIZE - 1)
        .ok_or(Errno::ENOMEM)?
        & !(PAGE_SIZE - 1);
    let address = map_initfs_subrange(0, length, prot::READ)?;
    *cached = Some((address, length));
    // SAFETY: `address` is a fresh read-only initfs mapping of `length` bytes installed above;
    // it is never unmapped and stays valid for the process lifetime.
    let image = unsafe { core::slice::from_raw_parts(address as *const u8, length) };
    raven_initfs::Initfs::parse_metadata(image).map_err(|_| Errno::EINVAL)
}

/// Borrow one file from the kernel-verified boot archive for the duration of `read`.
#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
pub fn with_initfs_entry<T>(
    entry: raven_initfs::MetadataEntry<'_>,
    read: impl FnOnce(&[u8]) -> T,
) -> Result<T, Errno> {
    let offset = usize::try_from(entry.data_offset).map_err(|_| Errno::EINVAL)?;
    let len = usize::try_from(entry.data_len).map_err(|_| Errno::EINVAL)?;
    with_initfs_subrange(offset, len, prot::READ, read)
}

/// Map `[offset, offset + len)` of the verified initfs, run `read`, then unmap it.
///
/// The kernel refuses a range outside the boot witness. The closure sees exactly `len` bytes and
/// the mapping is removed before this function returns, so a consumer never keeps a payload
/// mapping alive. A zero-length range yields an empty slice without a syscall.
#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
pub fn with_initfs_subrange<T>(
    offset: usize,
    len: usize,
    protection: usize,
    read: impl FnOnce(&[u8]) -> T,
) -> Result<T, Errno> {
    if len == 0 {
        return Ok(read(&[]));
    }
    if !offset.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    let length = len.checked_add(PAGE_SIZE - 1).ok_or(Errno::ENOMEM)? & !(PAGE_SIZE - 1);
    let address = map_initfs_subrange(offset, length, protection)?;
    // SAFETY: `address` is a fresh mapping of `length >= len` readable bytes created above; the
    // closure may only borrow the slice for its own call and the mapping is unmapped afterwards.
    let bytes = unsafe { core::slice::from_raw_parts(address as *const u8, length) };
    let value = read(bytes.get(..len).ok_or(Errno::EINVAL)?);
    unmap(Handle::SELF_PROC, address, length)?;
    Ok(value)
}

/// Map `len` bytes of the boot initfs at `offset` and return the address.
///
/// The kernel validates the requested range against the verified boot witness and installs a
/// fresh range with the batch transaction; a request outside the validated payload fails with
/// `EINVAL`. A consumer that needs one entry maps only that entry's pages; [`map_initfs`] stays
/// the full-archive mapping. The returned mapping belongs to the caller and is not cached.
pub fn map_initfs_subrange(offset: usize, len: usize, protection: usize) -> Result<usize, Errno> {
    if len == 0 || !len.is_multiple_of(PAGE_SIZE) || !offset.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    map_object(Handle::INITFS, offset, len, protection, false)
}

/// Map `len` bytes of the initfs at [`INITFS_WINDOW`] and return the base address.
fn map_initfs_window(len: usize) -> Result<usize, Errno> {
    // SAFETY: MAP takes scalar arguments only; the kernel checks the handle rights, the fixed
    // user range and the fact that the window is still free.
    checked(unsafe {
        syscall6(
            Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            Handle::INITFS.0 as usize,
            0,
            INITFS_WINDOW,
            len,
            map::pack(prot::READ, map::FIXED),
        )
    })
}

/// Read and validate the C7 `total_size` from a mapped first page.
fn initfs_total_size(header: &[u8]) -> Result<usize, Errno> {
    let magic = header.get(..INITFS_MAGIC.len()).ok_or(Errno::EINVAL)?;
    if magic != INITFS_MAGIC {
        return Err(Errno::EINVAL);
    }
    let field = header
        .get(INITFS_TOTAL_SIZE_OFFSET..INITFS_TOTAL_SIZE_OFFSET + 8)
        .ok_or(Errno::EINVAL)?;
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(field);
    validate_initfs_size(u64::from_le_bytes(bytes))
}

/// Validate a C7 `total_size` against the page granularity and the fixed window.
fn validate_initfs_size(total: u64) -> Result<usize, Errno> {
    if total == 0 || !total.is_multiple_of(PAGE_SIZE as u64) {
        return Err(Errno::EINVAL);
    }
    let total = usize::try_from(total).map_err(|_| Errno::ENOMEM)?;
    let end = INITFS_WINDOW.checked_add(total).ok_or(Errno::ENOMEM)?;
    if end > USER_END {
        return Err(Errno::ENOMEM);
    }
    Ok(total)
}

/// Install a duplicate of `source` in `dest` with `rights`, returning the destination's handle.
///
/// This is the safe form of C14 `HANDLE_TRANSFER`: rights never grow (`new = source AND rights`),
/// and the destination process must have `WRITE`. `Handle::NONE` and an empty rights mask are
/// rejected before the syscall. Transferring to the calling process is `HANDLE_DUP`.
pub fn handle_transfer(dest: Handle, source: Handle, rights: Rights) -> Result<Handle, Errno> {
    validate_transfer(dest, source, rights)?;
    // SAFETY: HANDLE_TRANSFER takes scalar arguments only; the kernel validates both handles, the
    // destination's WRITE right and the source's TRANSFER right, and never grows rights.
    handle_from_ret(unsafe {
        syscall3(
            Syscall::HANDLE_TRANSFER as usize,
            dest.0 as usize,
            source.0 as usize,
            rights.0 as usize,
        )
    })
}

/// Install a duplicate of `source` in the scheme server behind `file`, returning its handle.
///
/// The returned value is valid in the server's table, not the caller's. The file must be a scheme
/// file the caller can read; the server receives `source` with `rights` (never more).
pub fn handle_transfer_file(file: Handle, source: Handle, rights: Rights) -> Result<Handle, Errno> {
    if file == Handle::NONE || source == Handle::NONE || rights == Rights::NONE {
        return Err(Errno::EINVAL);
    }
    // SAFETY: HANDLE_TRANSFER_FILE takes scalar arguments only; the kernel validates the file,
    // the source's TRANSFER right and intersects the destination rights.
    handle_from_ret(unsafe {
        syscall3(
            raven_abi::syscall::HANDLE_TRANSFER_FILE,
            file.0 as usize,
            source.0 as usize,
            rights.0 as usize,
        )
    })
}

/// Reject the arguments C14 defines as invalid before entering the kernel.
fn validate_transfer(dest: Handle, source: Handle, rights: Rights) -> Result<(), Errno> {
    if dest == Handle::NONE || source == Handle::NONE || rights == Rights::NONE {
        return Err(Errno::EINVAL);
    }
    Ok(())
}

#[cfg(test)]
#[path = "sys_ut.rs"]
mod tests;
