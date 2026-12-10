// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S998 fork handle inheritance. The child inherits a pipe write end, closes every visible
//! writer and then stays blocked on a second pipe. The parent must read EOF from the inherited
//! read end before it releases the child, proving the child's `close` reached the last writer
//! reference instead of leaving an abandoned handle alive until process exit.
//!
//! The fixture starts through `crt1` so the libc `fork` path runs with the real initialized TCB
//! and TLS image, exactly like the C qtest cases.

#![no_std]
#![no_main]

use core::ffi::c_int;

use raven_libc as _;

// A fixture that owns its `_start` still enters through `__raven_libc_start`; this is the same
// static non-PIE entry as `crt1.o`, kept here so the fixture links the libc rlib directly.
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".text",
    ".globl _start",
    ".type _start,@function",
    "_start:",
    "xor %ebp,%ebp",
    "mov %rsp,%rdi",
    "xor %esi,%esi",
    ".weak __rela_iplt_start",
    ".weak __rela_iplt_end",
    "lea __rela_iplt_start(%rip),%rdx",
    "lea __rela_iplt_end(%rip),%rcx",
    "lea main(%rip),%r8",
    "and $-16,%rsp",
    "call __raven_libc_start",
    "ud2",
    ".size _start,.-_start",
    ".section .note.GNU-stack,\"\",%progbits",
    options(att_syntax),
);

#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    ".text",
    ".globl _start",
    ".type _start,%function",
    "_start:",
    "mov x29, #0",
    "mov x30, #0",
    "mov x0, sp",
    "mov x1, #0",
    ".weak __rela_iplt_start",
    ".weak __rela_iplt_end",
    "adrp x2, __rela_iplt_start",
    "add x2, x2, :lo12:__rela_iplt_start",
    "adrp x3, __rela_iplt_end",
    "add x3, x3, :lo12:__rela_iplt_end",
    "adrp x4, main",
    "add x4, x4, :lo12:main",
    "and sp, x0, #-16",
    "bl __raven_libc_start",
    "brk #0",
    ".size _start,.-_start",
    ".section .note.GNU-stack,\"\",%progbits",
);

unsafe extern "C" {
    fn pipe(fds: *mut c_int) -> c_int;
    fn fork() -> c_int;
    fn close(fd: c_int) -> c_int;
    fn read(fd: c_int, buffer: *mut u8, count: usize) -> isize;
    fn write(fd: c_int, buffer: *const u8, count: usize) -> isize;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn _exit(status: c_int) -> !;
}

const START: &[u8] = b"fork-handles: start\n";
const OK: &[u8] = b"fork-handles: eof=1 sync=1 exited=1\nfork-handles: ok\n";
const FAIL: &[u8] = b"fork-handles: FAIL\n";

fn out(bytes: &[u8]) {
    // The qtest serial console is the kernel diagnostic sink, not a stdio descriptor.
    let _ = raven_libc_sys::sys::debug_write(bytes);
}

fn open_pipe() -> Option<[c_int; 2]> {
    let mut fds = [-1; 2];
    // SAFETY: `fds` is a live two-element array; a successful `pipe` writes both descriptors.
    (unsafe { pipe(fds.as_mut_ptr()) } == 0).then_some(fds)
}

fn close_fd(fd: c_int) {
    // SAFETY: the caller owns the descriptor; `close` only invalidates this process's entry.
    let _ = unsafe { close(fd) };
}

#[unsafe(no_mangle)]
pub extern "C" fn main(_argc: c_int, _argv: *const *const u8, _envp: *const *const u8) -> c_int {
    out(START);
    let (Some(data), Some(sync), Some(go)) = (open_pipe(), open_pipe(), open_pipe()) else {
        out(FAIL);
        return 1;
    };

    // SAFETY: `fork` takes no arguments and returns twice; the child owns a copied descriptor
    // table and the parent keeps its own.
    let pid = unsafe { fork() };
    if pid < 0 {
        out(FAIL);
        return 1;
    }
    if pid == 0 {
        // Child: close every visible writer, prove the close happened, then stay alive until
        // the parent has observed EOF.
        close_fd(data[0]);
        close_fd(sync[0]);
        close_fd(go[1]);
        close_fd(data[1]);
        let marker = b'C';
        // SAFETY: `marker` is a live one-byte buffer and `sync[1]` is the child's write end.
        if unsafe { write(sync[1], &marker, 1) } != 1 {
            // SAFETY: `_exit` terminates the child immediately with the given status.
            unsafe { _exit(2) };
        }
        let mut release = 0u8;
        // SAFETY: `release` is a live one-byte buffer; this blocks until the parent writes.
        let _ = unsafe { read(go[0], &mut release, 1) };
        close_fd(sync[1]);
        close_fd(go[0]);
        // SAFETY: `_exit` terminates the child immediately with the given status.
        unsafe { _exit(0) };
    }

    // Parent: only the child's inherited writer is left, so this read must reach EOF while the
    // child is still blocked on the go pipe.
    close_fd(data[1]);
    close_fd(sync[1]);
    close_fd(go[0]);
    let mut byte = 0u8;
    // SAFETY: `byte` is a live one-byte buffer and `data[0]` is the parent's read end.
    let eof = unsafe { read(data[0], &mut byte, 1) } == 0;
    let mut marker = 0u8;
    // SAFETY: `marker` is a live one-byte buffer; the child wrote exactly one byte before EOF.
    let synced = unsafe { read(sync[0], &mut marker, 1) } == 1 && marker == b'C';
    let go_byte = b'G';
    // SAFETY: `go_byte` is a live one-byte buffer and `go[1]` is the parent's write end.
    let _ = unsafe { write(go[1], &go_byte, 1) };
    let mut status: c_int = -1;
    // SAFETY: `status` is a live int and `pid` is the child returned by `fork`.
    let waited = unsafe { waitpid(pid, &mut status, 0) } == pid;
    let exited = waited && status == 0;
    close_fd(data[0]);
    close_fd(sync[0]);
    close_fd(go[1]);

    if eof && synced && exited {
        out(OK);
        0
    } else {
        out(FAIL);
        1
    }
}
