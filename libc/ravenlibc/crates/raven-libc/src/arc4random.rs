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
use core::cell::UnsafeCell;
#[cfg(target_os = "none")]
use core::ffi::c_void;
#[cfg(target_os = "none")]
use core::sync::atomic::AtomicBool;
#[cfg(any(target_os = "none", test))]
use core::sync::atomic::{AtomicI32, AtomicU8, Ordering};

#[cfg(any(target_os = "none", test))]
use raven_libc_malloc::Entropy;
#[cfg(target_os = "none")]
use raven_libc_rand::ForkEvents;
#[cfg(any(target_os = "none", test))]
use raven_libc_rand::{Arc4Random, RandPlatform};
#[cfg(any(target_os = "none", test))]
use raven_libc_thread::fork::register_lock;
#[cfg(target_os = "none")]
use raven_libc_thread::raw::SysKernel;
#[cfg(target_os = "none")]
use raven_libc_thread::sync::lock;
#[cfg(any(target_os = "none", test))]
use raven_libc_thread::sync::rank;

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

/// The process generator state and its normal-path access lock.
///
/// This replaces the generic [`crate::personality_common::Global`] cell because the fork child
/// must wipe the inherited state without taking a lock that a vanished parent thread may have
/// owned: the generic cell spins on its own word before the closure runs (NetBSD
/// `arc4random_atfork_child` re-initialises the generator lock rather than waiting).
#[cfg(target_os = "none")]
struct StateCell {
    locked: AtomicBool,
    value: UnsafeCell<Arc4Random>,
}

// SAFETY: `with` holds `locked` for the whole closure and the value never moves; `reset_child`
// runs in the one-threaded fork child, before any other child thread can exist.
#[cfg(target_os = "none")]
unsafe impl Sync for StateCell {}

#[cfg(target_os = "none")]
impl StateCell {
    const fn new() -> Self {
        Self {
            locked: AtomicBool::new(false),
            value: UnsafeCell::new(Arc4Random::new()),
        }
    }

    fn with<R>(&self, f: impl FnOnce(&mut Arc4Random) -> R) -> R {
        while self.locked.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        // SAFETY: the spin word gives this closure the only live reference for its duration.
        let value = unsafe { &mut *self.value.get() };
        let result = f(value);
        self.locked.store(false, Ordering::Release);
        result
    }

    /// Wipe the inherited generator in the fork child, ignoring a normal-path lock word that
    /// only a vanished parent thread could have held.
    fn reset_child<R>(&self, f: impl FnOnce(&mut Arc4Random) -> R) -> R {
        self.locked.store(false, Ordering::Release);
        // SAFETY: the fork child has one thread and this is its first generator access.
        let value = unsafe { &mut *self.value.get() };
        f(value)
    }
}

#[cfg(target_os = "none")]
static STATE: StateCell = StateCell::new();

/// The state lock, registered with the fork lock registry so the child repairs it.
#[cfg(any(target_os = "none", test))]
static GATE: AtomicI32 = AtomicI32::new(0);
#[cfg(any(target_os = "none", test))]
const GATE_UNREGISTERED: u8 = 0;
#[cfg(any(target_os = "none", test))]
const GATE_REGISTERING: u8 = 1;
#[cfg(any(target_os = "none", test))]
const GATE_REGISTERED: u8 = 2;
#[cfg(any(target_os = "none", test))]
static GATE_STATE: AtomicU8 = AtomicU8::new(GATE_UNREGISTERED);

/// Register [`GATE`] exactly once, before it can be taken by `fork` (NetBSD
/// `arc4random_atfork_child` re-initialises the generator lock in the child).
#[cfg(any(target_os = "none", test))]
fn register_gate() {
    match GATE_STATE.compare_exchange(
        GATE_UNREGISTERED,
        GATE_REGISTERING,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => {
            register_lock(&GATE, rank::SUBSYSTEM);
            GATE_STATE.store(GATE_REGISTERED, Ordering::Release);
        }
        Err(GATE_REGISTERING) => {
            while GATE_STATE.load(Ordering::Acquire) != GATE_REGISTERED {
                core::hint::spin_loop();
            }
        }
        Err(_) => {}
    }
}

/// Run `f` with the process generator under its fork-registered lock.
#[cfg(target_os = "none")]
fn with_state<R>(f: impl FnOnce(&mut Arc4Random) -> R) -> R {
    register_gate();
    // A fork child has one thread; a lock word inherited from a parent thread that was
    // drawing at fork time must not park the survivor. `fork_child` zeroes registered words,
    // and this clear covers a fork that raced the one-time registration.
    if raven_libc_thread::state_probe::threads() == 1 {
        GATE.store(0, Ordering::Release);
    }
    let kernel = SysKernel::new();
    lock::lock(&kernel, &GATE);
    let result = STATE.with(f);
    lock::unlock(&kernel, &GATE);
    result
}

/// Re-initialise the generator gate in the fork child (NetBSD `arc4random_atfork_child`
/// re-initialises the mutex instead of waiting for the thread that owned it). The child has
/// one thread, so the inherited lock word cannot belong to a live owner, and the one-time
/// registration is settled complete rather than waiting for a registrant that is gone.
#[cfg(any(target_os = "none", test))]
fn settle_gate_after_fork() {
    GATE.store(0, Ordering::Release);
    GATE_STATE.store(GATE_REGISTERED, Ordering::Release);
}

/// The child side of `fork`: wipe the inherited generator before any child draw.
#[cfg(target_os = "none")]
pub(crate) fn reset_after_fork() {
    settle_gate_after_fork();
    STATE.reset_child(|state| state.postfork_child());
}

/// `arc4random`.
///
/// A real 32-bit draw from the same audited CSPRNG state as `arc4random_buf`. A failed or
/// weak entropy fill takes the established fatal `no_entropy` path; there is no seed, clock
/// or `rand()` fallback (OpenBSD `arc4random.c`).
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "C" fn arc4random() -> u32 {
    with_state(|state| next_u32(state, &ShellEntropy, &ShellRandPlatform))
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
    with_state(|state| state.random_buf(&ShellEntropy, &ShellRandPlatform, bytes));
}

/// `arc4random_stir`: force a reseed from the kernel entropy on the next draw
/// (NetBSD `gen/arc4random.c`, the `arc4random_prng_addrandom` stir without
/// caller data).
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "C" fn arc4random_stir() {
    with_state(|state| state.stir());
}

/// `arc4random_uniform`.
///
/// `upper_bound < 2` returns 0 without a draw; otherwise the existing rejection loop
/// returns a uniform value in `[0, upper_bound)`.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "C" fn arc4random_uniform(upper_bound: u32) -> u32 {
    with_state(|state| {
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
