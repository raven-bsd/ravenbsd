// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `<stdio.h>` exports (`02-api-surface` I16 I25 P31 X20 X21 X23 X24 X26 L12 L16 Z15).
//!
//! The variadic entry symbols are C59 trampolines; the `v*` bodies are the FILE glue of C56 and
//! the engine of C43. `stdin`/`stdout`/`stderr` are pointers to the `.bss` objects of the C56
//! stdio state (R-19), not objects of this crate.
//!
//! The residual package-compat exports below forward to the audited engines: the stdio_ext
//! queries in `raven-libc-stdio`, the spawn action list in `raven-libc-proc` and the wide copy
//! in `raven-libc-stdio`. They live on this member because K656 owns only this shell path.

use core::ffi::{c_char, c_int, c_void};

use raven_libc_abi::structs::PosixSpawnFileActionsT;

use crate::stdio::file::file as stream_file;

pub(crate) mod asprintf;
pub(crate) mod file;
pub(crate) mod fmtcheck;
pub(crate) mod getpass;
pub(crate) mod gets;
pub(crate) mod open_wmemstream;
pub(crate) mod popen;
pub(crate) mod stderr;
pub(crate) mod stdin;
pub(crate) mod stdout;
pub(crate) mod streams;
pub(crate) mod tmpfile;
pub(crate) mod trampolines;
pub(crate) mod trampolines_scanf;
pub(crate) mod trampolines_wide;
pub(crate) mod trampolines_wide_scan;
pub(crate) mod va;
pub(crate) mod vdprintf;
pub(crate) mod vfprintf;
pub(crate) mod vfwprintf;
pub(crate) mod vprintf;
pub(crate) mod vsnprintf;
pub(crate) mod vsprintf;
pub(crate) mod vsscanf;
pub(crate) mod vswscanf;
pub(crate) mod vwprintf;
#[path = "fgetwc.rs"]
pub(crate) mod wide;
pub(crate) mod wide_ops;

/// `__fsetlocking`: select the stdio locking mode and return the previous one.
///
/// # Safety
/// `stream` is NULL or a FILE from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __fsetlocking(stream: *mut c_void, kind: c_int) -> c_int {
    stream_file(stream).map_or(raven_libc_stdio::ext::FSETLOCKING_INTERNAL, |target| {
        raven_libc_stdio::ext::__fsetlocking(target, kind)
    })
}

/// `wmempcpy`: copy `n` wide units and return the end of the destination.
///
/// # Safety
/// `dst` is writable and `src` readable for `n` units; they do not overlap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wmempcpy(dst: *mut u32, src: *const u32, n: usize) -> *mut u32 {
    if dst.is_null() || src.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: the caller's non-overlapping arrays of `n` units.
    let (target, source) = unsafe {
        (
            core::slice::from_raw_parts_mut(dst, n),
            core::slice::from_raw_parts(src, n),
        )
    };
    let count = raven_libc_stdio::ext::wmempcpy(target, source);
    // SAFETY: `dst` has `count == n` writable units.
    unsafe { dst.add(count) }
}

/// `posix_spawn_file_actions_addchdir`: the FreeBSD alias of `..._addchdir_np`.
///
/// # Safety
/// `actions` is a writable file-action blob and `path` is NUL terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawn_file_actions_addchdir(
    actions: *mut PosixSpawnFileActionsT,
    path: *const c_char,
) -> c_int {
    // SAFETY: forwarded C contract.
    unsafe {
        crate::process::posix_spawn_file_actions_addchdir_np::posix_spawn_file_actions_addchdir_np(
            actions, path,
        )
    }
}
