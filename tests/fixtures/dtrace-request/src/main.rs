// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native controls, syscall/result correlation and ring-full accounting.

#![no_std]
#![no_main]

use core::cell::UnsafeCell;
use raven_abi::{errno::Errno, syscall::THREAD_SELF, types::Handle};
use raven_dtrace_core::{
    capture::{CaptureInfo, CaptureRecord, INFO_BYTES, RECORD_BYTES},
    capture_abi as abi,
};
use raven_rt::{entry, println, sys};

entry!(main);

#[repr(align(16))]
struct Stack(UnsafeCell<[u8; 16384]>);
// SAFETY: only the child thread uses this private forked stack; the parent never accesses its bytes.
unsafe impl Sync for Stack {}
static STACK: Stack = Stack(UnsafeCell::new([0; 16384]));

fn control(op: usize, args: [usize; 5]) -> Result<usize, Errno> {
    // SAFETY: each call below supplies live exact-size buffers or deliberate invalid ranges
    // to the kernel's fault-safe control handlers; the trap cannot dereference in userspace.
    Errno::from_ret(unsafe {
        sys::syscall6(
            abi::CAPTURE,
            op,
            args[0],
            args[1],
            args[2],
            args[3],
            args[4],
        )
    })
}

fn info(id: usize) -> Result<CaptureInfo, Errno> {
    let mut bytes = [0; INFO_BYTES];
    control(
        abi::INFO,
        [id, bytes.as_mut_ptr() as usize, INFO_BYTES, 0, 0],
    )?;
    CaptureInfo::decode(&bytes).ok_or(Errno::EPROTO)
}

extern "C" fn child(_: usize) -> ! {
    if control(abi::INFO, [1, 0, INFO_BYTES, 0, 0]) != Err(Errno::EPERM) {
        sys::thread_exit(2);
    }
    // SAFETY: PROC_SETCRED_EX which=1 is the kernel setuid operation; no pointer operands.
    let dropped = Errno::from_ret(unsafe { sys::syscall6(0x3b, 1, 1000, 0, 0, 0, 0) });
    if dropped.is_err() {
        sys::thread_exit(3)
    }
    for (op, args) in [
        (abi::BEGIN, [1, 1, 1, 1000, 0]),
        (abi::READ, [1, 0, 1, RECORD_BYTES, 0]),
        (abi::INFO, [1, 0, INFO_BYTES, 0, 0]),
        (abi::SEAL, [1, 0, 0, 0, 0]),
        (abi::END, [1, 0, 0, 0, 0]),
    ] {
        if control(op, args) != Err(Errno::EPERM) {
            sys::thread_exit(4)
        }
    }
    for _ in 0..3000 {
        // SAFETY: both calls take no pointers; 0x7fff deliberately requests ENOSYS.
        unsafe {
            let _ = sys::syscall0(THREAD_SELF);
            let _ = sys::syscall0(0x7fff);
        }
    }
    sys::thread_exit(0)
}

fn run() -> Result<(), &'static str> {
    let child_process = sys::proc_fork(Handle::SELF_PROC).map_err(|_| "fork")?;
    // SAFETY: PROC_HANDLE_INFO takes an existing process handle and no user pointer.
    let pid = Errno::from_ret(unsafe { sys::syscall1(0x3e, child_process.0 as usize) })
        .map_err(|_| "pid")?;
    if control(abi::BEGIN, [2, 1, pid, 1000, 0]) != Err(Errno::EINVAL) {
        return Err("version");
    }
    let id = control(abi::BEGIN, [1, 1, pid, 1000, 0]).map_err(|_| "begin")?;
    if control(abi::BEGIN, [1, 1, pid, 1000, 0]) != Err(Errno::EBUSY) {
        return Err("double begin");
    }
    if control(abi::READ, [id, 0, 65, RECORD_BYTES, 0]) != Err(Errno::EINVAL) {
        return Err("read cap");
    }
    if control(abi::READ, [id, 0, 1, 1, 0]) != Err(Errno::EINVAL) {
        return Err("stride");
    }
    if control(abi::END, [id + 1, 0, 0, 0, 0]) != Err(Errno::ESRCH) {
        return Err("generation");
    }
    let thread = sys::thread_create_ex(
        child_process,
        child as *const () as usize,
        STACK.0.get() as usize + 16384,
        0,
        0,
    )
    .map_err(|_| "thread")?;
    if sys::proc_wait(child_process).map_err(|_| "wait")? != 0 {
        return Err("child exit");
    }
    control(abi::SEAL, [id, 0, 0, 0, 0]).map_err(|_| "seal")?;
    let before = info(id).map_err(|_| "info")?;
    if before.attempts == 0 {
        return Err("no events");
    }
    if control(abi::READ, [id, 0x3000_0000, 1, RECORD_BYTES, 0]) != Err(Errno::EFAULT) {
        return Err("copy fault");
    }
    if info(id).map_err(|_| "copy info")?.copy_lost != 1 {
        return Err("copy loss");
    }
    let mut total = 0u64;
    let mut entry = false;
    let mut errno = false;
    loop {
        let mut bytes = [[0u8; RECORD_BYTES]; 64];
        let count = control(
            abi::READ,
            [id, bytes.as_mut_ptr() as usize, 64, RECORD_BYTES, 0],
        )
        .map_err(|_| "read")?;
        if count == 0 {
            break;
        }
        if count > bytes.len() {
            return Err("oversized read");
        }
        for bytes in &bytes[..count] {
            let event = CaptureRecord::decode(bytes).ok_or("decode")?;
            if event.pid != pid as u64 {
                return Err("pid filter");
            }
            entry |= event.kind == 1;
            errno |=
                event.kind == 2 && event.op == 0x7fff && event.status == i32::from(Errno::ENOSYS.0);
            total += 1;
        }
    }
    let after = info(id).map_err(|_| "final info")?;
    let full: u64 = after.cpus.iter().map(|cpu| cpu.dropped_full).sum();
    if !entry
        || !errno
        || after.pending != 0
        || total + full + after.unsupported_cpu + after.copy_lost != after.attempts
    {
        return Err("accounting");
    }
    println!(
        "dtrace-request: events={total} full={full} attempts={}",
        after.attempts
    );
    control(abi::END, [id, 0, 0, 0, 0]).map_err(|_| "end")?;
    if info(id).is_ok() {
        return Err("released generation");
    }
    let _ = sys::handle_close(thread);
    let _ = sys::handle_close(child_process);
    Ok(())
}

fn main(_: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("dtrace-request-control: ok");
            0
        }
        Err(error) => {
            println!("dtrace-request-control: FAIL {error}");
            1
        }
    }
}
