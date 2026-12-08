// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `dlsym(3)`.
//!
//! FreeBSD `rtld.c::dlsym` passes `__builtin_return_address(0)` to `do_dlsym`; that address
//! selects the caller-relative object for `RTLD_NEXT`. The public C entry must capture it before
//! any Rust frame exists, so the entry is a naked tail jump that moves the return address into
//! the third argument and continues in [`dlsym_with_caller`].
use core::ffi::{c_char, c_void};

use super::table;

/// `dlsym` (x86-64): `rdi`/`rsi` are the arguments, `[rsp]` is the caller return address.
///
/// # Safety
/// The C ABI caller passes a NUL-terminated name and a live or special handle.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlsym(_handle: *mut c_void, _name: *const c_char) -> *mut c_void {
    core::arch::naked_asm!(
        "mov rdx, [rsp]",
        "jmp {inner}",
        inner = sym dlsym_with_caller,
    );
}

/// `dlsym` (AArch64): `x0`/`x1` are the arguments, `x30` is the caller return address.
///
/// # Safety
/// The C ABI caller passes a NUL-terminated name and a live or special handle.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlsym(_handle: *mut c_void, _name: *const c_char) -> *mut c_void {
    core::arch::naked_asm!(
        "mov x2, x30",
        "b {inner}",
        inner = sym dlsym_with_caller,
    );
}

/// `dlsym` (RISC-V): `a0`/`a1` are the arguments, `ra` is the caller return address.
///
/// # Safety
/// The C ABI caller passes a NUL-terminated name and a live or special handle.
#[cfg(target_arch = "riscv64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlsym(_handle: *mut c_void, _name: *const c_char) -> *mut c_void {
    core::arch::naked_asm!(
        "mv a2, ra",
        "tail {inner}",
        inner = sym dlsym_with_caller,
    );
}

/// The `dlsym` body with the public caller's return address.
///
/// # Safety
/// `name` is a NUL-terminated string; `handle` is a live handle or a special handle.
unsafe extern "C" fn dlsym_with_caller(
    handle: *mut c_void,
    name: *const c_char,
    caller: usize,
) -> *mut c_void {
    let table = table::get();
    if table.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: the table was installed by the loader; the caller supplies the string.
    unsafe { ((*table).dlsym)(handle.cast(), name.cast(), caller).cast() }
}
