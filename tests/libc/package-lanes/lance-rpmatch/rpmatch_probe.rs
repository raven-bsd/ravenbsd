// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K652 `rpmatch` host-run probe.
//!
//! The program is `x86_64-unknown-none` machine code linked against the packed
//! `libc.a` and executed natively on a Linux x86-64 host, the same mechanism as
//! the C60 host-run fixtures. It calls the real exported `rpmatch` so the
//! donor's C-locale `YESEXPR`/`NOEXPR` result contract is checked on the exact
//! candidate archive, not on a copy of the logic.
#![no_std]
#![no_main]

use core::arch::asm;

// The host-run bump allocator C60 uses: `regcomp` allocates, and a Linux host
// cannot serve Raven's page provider.
include!("../../../../libc/ravenlibc/crates/raven-libc/hostrun/alloc.rs");

unsafe fn write(bytes: &[u8]) {
    let result: isize;
    // SAFETY: Linux write(2) with a valid buffer.
    unsafe {
        asm!("syscall", in("rax") 1usize, in("rdi") 1usize, in("rsi") bytes.as_ptr(), in("rdx") bytes.len(), lateout("rax") result, lateout("rcx") _, lateout("r11") _, options(nostack));
    }
    let _ = result;
}

unsafe fn exit(code: i32) -> ! {
    // SAFETY: Linux exit_group(2) never returns.
    unsafe { asm!("syscall", in("rax") 231usize, in("rdi") code as usize, options(noreturn)) }
}

fn fail(index: u32) -> ! {
    let mut text = *b"K652 FAIL 00\n";
    if let Some(tens) = text.get_mut(10) {
        *tens = b'0' + u8::try_from(index / 10).unwrap_or(0);
    }
    if let Some(ones) = text.get_mut(11) {
        *ones = b'0' + u8::try_from(index % 10).unwrap_or(0);
    }
    // SAFETY: fixed local buffer.
    unsafe { write(&text) };
    // SAFETY: exit_group never returns.
    unsafe { exit(i32::try_from(index).unwrap_or(1)) }
}

fn expect(index: u32, response: *const u8, want: i32) {
    // SAFETY: `response` is NULL or a NUL-terminated literal; `rpmatch` owns no state.
    let got = unsafe { rpmatch(response) };
    if got != want {
        // SAFETY: diagnostic write of fixed text.
        unsafe { write(b"K652 unexpected rpmatch result\n") };
        fail(index);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    // C locale YESEXPR is ^[yY], NOEXPR is ^[nN]; both are prefix matches.
    expect(1, c"y".as_ptr().cast::<u8>(), 1);
    expect(2, c"Y".as_ptr().cast::<u8>(), 1);
    expect(3, c"yes".as_ptr().cast::<u8>(), 1);
    expect(4, c"Yes, remove it".as_ptr().cast::<u8>(), 1);
    expect(5, c"n".as_ptr().cast::<u8>(), 0);
    expect(6, c"N".as_ptr().cast::<u8>(), 0);
    expect(7, c"no".as_ptr().cast::<u8>(), 0);
    expect(8, c"No, keep it".as_ptr().cast::<u8>(), 0);
    expect(9, c"".as_ptr().cast::<u8>(), -1);
    expect(10, c"maybe".as_ptr().cast::<u8>(), -1);
    expect(11, c" yes".as_ptr().cast::<u8>(), -1);
    expect(12, core::ptr::null(), -1);
    // SAFETY: fixed success text.
    unsafe { write(b"K652 rpmatch probe: OK\n") };
    // SAFETY: all checks passed.
    unsafe { exit(0) }
}

unsafe extern "C" {
    fn rpmatch(response: *const u8) -> i32;
}
