// SPDX-License-Identifier: MIT
// Copyright © 2005-2020 Rich Felker, et al.
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: transpiled from musl:src/signal/aarch64/sigsetjmp.s @ 7813e9119eb5fe681b6750b8a033a0490bca0941
// donor file has no per-file header; covered by musl/COPYRIGHT
//
// Permission is hereby granted, free of charge, to any person obtaining
// a copy of this software and associated documentation files (the
// "Software"), to deal in the Software without restriction, including
// without limitation the rights to use, copy, modify, merge, publish,
// distribute, sublicense, and/or sell copies of the Software, and to
// permit persons to whom the Software is furnished to do so, subject to
// the following conditions:
//
// The above copyright notice and this permission notice shall be
// included in all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
// EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
// MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
// IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
// CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
// TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
// SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

//! AArch64 `sigsetjmp` and tail, re-based onto `__fl` 256 / `__ss` 264 / mask pointer 280.
//!
//! The tail runs in the returned-to context, so the saved mask must be the kernel's
//! authoritative word: [`sigsetjmp_tail_rust`] reads it with `SIGPROCMASK` on the initial
//! return and installs it on `siglongjmp`. The TCB `sigmask` remains only the libc mirror and
//! is kept in step with that result.

#[cfg(target_os = "none")]
use raven_libc_abi::generated::signal::SIG_SETMASK;

core::arch::global_asm!(
    r#"
    .text
    .global __rl_sigsetjmp
    .hidden __rl_sigsetjmp
    .type __rl_sigsetjmp,%function
__rl_sigsetjmp:
    cbz x1, 1f
    str x30, [x0,#256]
    str x19, [x0,#272]
    str x2, [x0,#280]
    mov x19, x0
    bl __rl_setjmp
    mov w1, w0
    mov x0, x19
    ldr x2, [x0,#280]
    ldr x30, [x0,#256]
    ldr x19, [x0,#272]
    b __rl_sigsetjmp_tail
1:
    b __rl_setjmp

    .global __rl_sigsetjmp_tail
    .hidden __rl_sigsetjmp_tail
    .type __rl_sigsetjmp_tail,%function
__rl_sigsetjmp_tail:
    stp x29, x30, [sp, #-16]!
    mov x29, sp
    bl {tail}
    ldp x29, x30, [sp], #16
    ret
"#,
    tail = sym sigsetjmp_tail_rust,
);

/// Save or restore the authoritative kernel mask for one `sigsetjmp`/`siglongjmp` round.
///
/// `buffer` is a live `JmpBuf`, `ret` is the `setjmp` return value and `mask` is null or the
/// calling thread's `Pthread.sigmask` mirror. `ret == 0` is the initial return: the kernel mask
/// is captured into `__ss`. Any other value is the `siglongjmp` resume: the saved `__ss` word
/// is installed again. The mirror is updated from the same result.
#[unsafe(no_mangle)]
pub extern "C" fn sigsetjmp_tail_rust(buffer: *mut u8, ret: i32, mask: *mut u64) -> i32 {
    if buffer.is_null() {
        return ret;
    }
    // SAFETY: `buffer` is a live `JmpBuf` (`JMP_SS_OFFSET + 8 <= size_of::<JmpBuf>()`) and
    // `mask` is null or a live caller-owned u64.
    unsafe {
        let saved = buffer.add(super::JMP_SS_OFFSET).cast::<u64>();
        if ret == 0 {
            let word = read_mask(mask);
            saved.write(word);
            if !mask.is_null() {
                mask.write(word);
            }
        } else {
            let word = saved.read();
            install_mask(mask, word);
        }
    }
    ret
}

#[cfg(target_os = "none")]
fn read_mask(_mirror: *mut u64) -> u64 {
    let mut word = 0u64;
    let _ = raven_libc_sys::signal::sigprocmask(SIG_SETMASK, None, Some(&mut word));
    word
}

#[cfg(target_os = "none")]
fn install_mask(mirror: *mut u64, word: u64) {
    let _ = raven_libc_sys::signal::sigprocmask(SIG_SETMASK, Some(word), None);
    if !mirror.is_null() {
        // SAFETY: the caller passes null or a live u64.
        unsafe { mirror.write(word) };
    }
}

#[cfg(not(target_os = "none"))]
fn read_mask(mirror: *mut u64) -> u64 {
    if mirror.is_null() {
        0
    } else {
        // SAFETY: the caller passes null or a live u64.
        unsafe { mirror.read() }
    }
}

#[cfg(not(target_os = "none"))]
fn install_mask(mirror: *mut u64, word: u64) {
    if !mirror.is_null() {
        // SAFETY: the caller passes null or a live u64.
        unsafe { mirror.write(word) };
    }
}
