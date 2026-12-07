// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S881 aarch64 `protect` completion fixture.
//!
//! A worker thread reads one anonymous page while the controller toggles the page between
//! read-only and read-write. The worker runs on another CPU of the same address space, so each
//! `protect` must publish a remote TLB shootdown and return success only when every target
//! acknowledged it. A failed completion is reported as a syscall error and fails the row.

#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, prot};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys;

entry!(main);

const PAGE: usize = 4096;
/// Rounds of read-only/read-write protection changes.
const ROUNDS: u32 = 8;
/// Bounded handshake budget; a spin count, not a wall-clock claim.
const POLL_LIMIT: u32 = 20_000_000;
const VALUE: u64 = 0x5188_5188_5188_5188;

/// Address the worker samples (published before the thread starts).
static MAP_ADDR: AtomicUsize = AtomicUsize::new(0);
/// Round the controller has published.
static GO: AtomicU32 = AtomicU32::new(0);
/// Last round the worker finished.
static DONE: AtomicU32 = AtomicU32::new(0);
/// Last value the worker observed.
static SEEN: AtomicU64 = AtomicU64::new(0);
/// Controller is done; the worker exits.
static STOP: AtomicU32 = AtomicU32::new(0);
/// The worker has left its sampling loop.
static WORKER_DONE: AtomicU32 = AtomicU32::new(0);

fn fail(message: &str) -> i32 {
    println!("s881-protect: fail {message}");
    1
}

fn protect(proc: Handle, addr: usize, len: usize, protection: usize) -> Result<(), Errno> {
    // SAFETY: the register convention is the S24 ABI; the kernel validates the process handle,
    // the range and the protection bits.
    Errno::from_ret(unsafe {
        sys::syscall6(
            Syscall::PROTECT as usize,
            proc.0 as usize,
            addr,
            len,
            protection,
            0,
            0,
        )
    })
    .map(|_| ())
}

extern "C" fn worker(_arg: usize) -> ! {
    let mut last = 0u32;
    loop {
        if STOP.load(Ordering::Acquire) != 0 {
            break;
        }
        let round = GO.load(Ordering::Acquire);
        if round == 0 || round == last {
            core::hint::spin_loop();
            continue;
        }
        let address = MAP_ADDR.load(Ordering::Acquire);
        // SAFETY: the address is the controller's live mapping and the GO/DONE handshake keeps
        // it mapped while the worker samples it.
        let value = unsafe { core::ptr::read_volatile(address as *const u64) };
        SEEN.store(value, Ordering::Release);
        DONE.store(round, Ordering::Release);
        last = round;
    }
    WORKER_DONE.store(1, Ordering::Release);
    sys::thread_exit(0)
}

fn wait_round(round: u32) -> Result<(), Errno> {
    let mut spins = 0u32;
    while DONE.load(Ordering::Acquire) != round {
        sys::yield_now();
        spins = spins.saturating_add(1);
        if spins > POLL_LIMIT {
            println!("s881-protect: sample timeout round={round}");
            return Err(Errno::ETIMEDOUT);
        }
    }
    Ok(())
}

fn start_worker() -> Result<(), Errno> {
    let stack = sys::map_anonymous(8usize.saturating_mul(PAGE))?;
    let stack_top = stack.saturating_add(8usize.saturating_mul(PAGE));
    let _handle = sys::thread_create(
        Handle::SELF_PROC,
        worker as *const () as usize,
        stack_top,
        0,
    )?;
    Ok(())
}

fn main(_args: raven_rt::Args) -> i32 {
    let address = match sys::map_anonymous(2usize.saturating_mul(PAGE)) {
        Ok(address) => address,
        Err(error) => {
            println!("s881-protect: map failed errno={}", error.0);
            return 1;
        }
    };
    // SAFETY: the anonymous mapping is writable and at least one page long.
    unsafe {
        core::ptr::write_volatile(address as *mut u64, VALUE);
    }
    MAP_ADDR.store(address, Ordering::Release);

    if let Err(error) = start_worker() {
        println!("s881-protect: thread create failed errno={}", error.0);
        return 1;
    }

    let mut round = 1u32;
    while round <= ROUNDS {
        if let Err(error) = protect(Handle::SELF_PROC, address, PAGE, prot::READ) {
            println!("s881-protect: read-only round={round} errno={}", error.0);
            return 1;
        }
        if let Err(error) =
            protect(Handle::SELF_PROC, address, PAGE, prot::READ | prot::WRITE)
        {
            println!("s881-protect: read-write round={round} errno={}", error.0);
            return 1;
        }
        GO.store(round, Ordering::Release);
        if let Err(error) = wait_round(round) {
            println!("s881-protect: worker round={round} errno={}", error.0);
            return fail("worker");
        }
        let observed = SEEN.load(Ordering::Acquire);
        if observed != VALUE {
            println!("s881-protect: stale round={round} seen={observed:#x}");
            return fail("stale");
        }
        round = round.saturating_add(1);
    }

    STOP.store(1, Ordering::Release);
    GO.store(ROUNDS.saturating_add(1), Ordering::Release);
    let mut spins = 0u32;
    while WORKER_DONE.load(Ordering::Acquire) == 0 {
        if spins > POLL_LIMIT {
            return fail("worker join");
        }
        sys::yield_now();
        spins = spins.saturating_add(1);
    }

    println!("s881-protect: protect-ok rounds={ROUNDS}");
    println!("s881-protect: ok");
    0
}
