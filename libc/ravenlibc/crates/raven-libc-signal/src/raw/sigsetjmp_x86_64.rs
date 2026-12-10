// SPDX-License-Identifier: MIT
// Copyright © 2005-2020 Rich Felker, et al.
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: transpiled from musl:src/signal/x86_64/sigsetjmp.s @ 7813e9119eb5fe681b6750b8a033a0490bca0941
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

//! x86-64 `sigsetjmp` and its tail, re-based onto the 392-byte `jmp_buf`.
//!
//! `__fl` is at 256 and `__ss` at 264 (`__ss[0]` mask, `__ss[1]` scratch, `__ss[2]` our mask
//! pointer). musl's offsets 64/72+8 are replaced; the tail is asm because it runs after the
//! jump. The `__ss` word is the kernel-authoritative mask; the `Pthread.sigmask` pointer is
//! only the mirror kept in step by the tail helper.

#[cfg(target_os = "none")]
use raven_libc_abi::generated::signal::SIG_SETMASK;

core::arch::global_asm!(
    r#"
    .text
    .global __rl_sigsetjmp
    .hidden __rl_sigsetjmp
    .type __rl_sigsetjmp,@function
__rl_sigsetjmp:
    test %esi,%esi
    jz 1f
    popq 256(%rdi)
    mov %rbx,272(%rdi)
    mov %rdx,280(%rdi)
    mov %rdi,%rbx
    call __rl_setjmp
    pushq 256(%rbx)
    mov %rbx,%rdi
    mov %eax,%esi
    mov 280(%rbx),%rdx
    mov 272(%rbx),%rbx
    jmp __rl_sigsetjmp_tail
1:
    jmp __rl_setjmp

    .global __rl_sigsetjmp_tail
    .hidden __rl_sigsetjmp_tail
    .type __rl_sigsetjmp_tail,@function
__rl_sigsetjmp_tail:
    sub $8,%rsp
    call {tail}
    add $8,%rsp
    ret
"#,
    tail = sym sigsetjmp_tail_rust,
    options(att_syntax)
);

/// Save or restore the authoritative kernel mask for one `sigsetjmp`/`siglongjmp` round.
///
/// `buffer` is a live `JmpBuf`, `ret` is the `setjmp` return value and `mask` is null or the
/// calling thread's `Pthread.sigmask` mirror. `ret == 0` is the initial return: the kernel mask
/// is captured into `__ss`. Any other value is the `siglongjmp` resume: the saved `__ss` word
/// is installed again. The mirror is updated from the same result. The explicit-word callers
/// (`sigsetjmp_with_mask`) keep their word-only behaviour on a host without a kernel.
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

// The AArch64 mask row is a host cross-compile inspection. Host it next to the raw assembly
// module the host build compiles; the AArch64 module only exists on the AArch64 target.
#[cfg(test)]
#[path = "sigsetjmp_aarch64_ut.rs"]
mod aarch64_tests;
