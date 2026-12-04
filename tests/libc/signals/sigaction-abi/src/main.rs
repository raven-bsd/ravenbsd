// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S194 sigaction layout probe. The product C ABI is the 152-byte FreeBSD-shaped
//! `struct sigaction` with a 128-byte `sigset_t`. The Rust toolchain's `libc` crate must expose
//! the same object: a query through a smaller struct lets `ravenlibc` write past the caller's
//! object, which is how the release brush's SIGWINCH registration corrupted its input stack.

use core::mem::{MaybeUninit, size_of};

const SIGACTION_BYTES: usize = 152;
const SIGSET_BYTES: usize = 128;
const SENTINEL: u8 = 0xA5;

fn main() {
    let action_bytes = size_of::<libc::sigaction>();
    let set_bytes = size_of::<libc::sigset_t>();
    println!("SIGACTION-ABI: sigaction={action_bytes} sigset={set_bytes}");

    // The query writes the previous action through the pointer. Fill a 256-byte object with a
    // sentinel and pass its start as `struct sigaction`; every byte past the Rust object's end
    // must stay untouched when the crate and the C ABI agree.
    let mut storage = [SENTINEL; 256];
    let old = storage.as_mut_ptr().cast::<libc::sigaction>();
    // SAFETY: `old` points at the first 152 bytes of a 256-byte live buffer; the null `new`
    // action makes this a pure query. The buffer outlives the call.
    let query = unsafe { libc::sigaction(libc::SIGWINCH, core::ptr::null(), old) };
    let overflow = storage[action_bytes..]
        .iter()
        .filter(|byte| **byte != SENTINEL)
        .count();
    println!("SIGACTION-ABI: query rc={query} overflow={overflow}");

    // Install the default action for SIGWINCH through the same struct. A rejected action means
    // the advertised layout and the kernel's accepted layout disagree.
    let action = MaybeUninit::<libc::sigaction>::zeroed();
    // SAFETY: `action` is zero-initialised, which is a valid `sigaction` with `SIG_DFL`.
    let mut action = unsafe { action.assume_init() };
    action.sa_sigaction = libc::SIG_DFL;
    // `sa_restorer` stays zero from `zeroed()`; naming it would bind the probe to one layout.
    // SAFETY: `action` is a live, fully initialised `sigaction`; a null `old` discards the
    // previous action.
    let install = unsafe { libc::sigaction(libc::SIGWINCH, &action, core::ptr::null_mut()) };
    println!("SIGACTION-ABI: install rc={install}");

    let ok = action_bytes == SIGACTION_BYTES
        && set_bytes == SIGSET_BYTES
        && overflow == 0
        && query == 0
        && install == 0;
    if ok {
        println!("SIGACTION-ABI: PASS");
        std::process::exit(0);
    }
    println!(
        "SIGACTION-ABI: FAIL expected sigaction={SIGACTION_BYTES} sigset={SIGSET_BYTES} overflow=0"
    );
    std::process::exit(1);
}
