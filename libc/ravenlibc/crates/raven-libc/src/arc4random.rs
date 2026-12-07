// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The `arc4random_buf` C-ABI export over the C50 state machine.
//!
//! The entropy comes from the kernel `GETRANDOM` through the platform `getentropy`. A failed,
//! unseeded or short kernel read is fatal (`no_entropy`, exit 134); a weak source is rejected
//! even when the read "succeeded". There is no `rand:`, clock or userspace fallback
//! (OpenBSD `arc4random.c`).

#[cfg(target_os = "none")]
use core::ffi::c_void;

#[cfg(any(target_os = "none", test))]
use raven_libc_malloc::Entropy;
#[cfg(any(target_os = "none", test))]
use raven_libc_rand::{Arc4Random, RandPlatform};

#[cfg(target_os = "none")]
use crate::personality_common::Global;

/// A successful platform read is strong only when the platform did not mark the source weak.
pub(crate) fn strong_entropy(read_ok: bool, weak: bool) -> bool {
    read_ok && !weak
}

/// One uniform draw in `[0, upper_bound)` from `next`.
///
/// The rejection loop is the existing OpenBSD port in `raven-libc-rand`; this wrapper is
/// the shared seam that the host tests exercise and the C export calls.
fn uniform_from<F: FnMut() -> u32>(upper_bound: u32, next: &mut F) -> u32 {
    raven_libc_rand::uniform_with(upper_bound, next)
}

/// One 32-bit draw from the shared state.
///
/// This is the seam the `arc4random` export and its host tests use; the body is the existing
/// OpenBSD `_rs_random_u32` port and nothing else.
#[cfg(any(target_os = "none", test))]
fn next_u32<E: Entropy, X: RandPlatform>(state: &mut Arc4Random, entropy: &E, platform: &X) -> u32 {
    state.random_u32(entropy, platform)
}

/// The platform entropy source.
#[cfg(target_os = "none")]
struct ShellEntropy;

#[cfg(target_os = "none")]
impl Entropy for ShellEntropy {
    fn fill(&self, buffer: &mut [u8]) -> bool {
        let read_ok = crate::ffi::platform::global().getentropy(buffer).is_ok();
        strong_entropy(read_ok, raven_libc_platform::random::entropy_weak())
    }
}

/// The fatal no-entropy path.
#[cfg(target_os = "none")]
struct ShellRandPlatform;

#[cfg(target_os = "none")]
impl RandPlatform for ShellRandPlatform {
    fn no_entropy(&self) -> ! {
        let _ = raven_libc_sys::sys::debug_write(b"arc4random: no entropy\n");
        raven_libc_sys::sys::exit(134)
    }
}

#[cfg(target_os = "none")]
static STATE: Global<Arc4Random> = Global::new(Arc4Random::new());

/// `arc4random`.
///
/// A real 32-bit draw from the same audited CSPRNG state as `arc4random_buf`. A failed or
/// weak entropy fill takes the established fatal `no_entropy` path; there is no seed, clock
/// or `rand()` fallback (OpenBSD `arc4random.c`).
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "C" fn arc4random() -> u32 {
    STATE.with(|state| next_u32(state, &ShellEntropy, &ShellRandPlatform))
}

/// `arc4random_buf`.
///
/// # Safety
/// `buffer` is NULL or writable for `length` bytes.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arc4random_buf(buffer: *mut c_void, length: usize) {
    if buffer.is_null() || length == 0 {
        return;
    }
    // SAFETY: the caller granted `length` writable bytes.
    let bytes = unsafe { core::slice::from_raw_parts_mut(buffer.cast::<u8>(), length) };
    STATE.with(|state| state.random_buf(&ShellEntropy, &ShellRandPlatform, bytes));
}

/// `arc4random_stir`: force a reseed from the kernel entropy on the next draw
/// (NetBSD `gen/arc4random.c`, the `arc4random_prng_addrandom` stir without
/// caller data).
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "C" fn arc4random_stir() {
    STATE.with(|state| state.stir());
}

/// `arc4random_uniform`.
///
/// `upper_bound < 2` returns 0 without a draw; otherwise the existing rejection loop
/// returns a uniform value in `[0, upper_bound)`.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "C" fn arc4random_uniform(upper_bound: u32) -> u32 {
    STATE.with(|state| {
        uniform_from(upper_bound, &mut || {
            state.random_u32(&ShellEntropy, &ShellRandPlatform)
        })
    })
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "arc4random_ut.rs"]
mod tests;
