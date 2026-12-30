// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S210 aarch64 two-CPU TLB shootdown late-acknowledgement fixture.
//!
//! The controller removes and remaps one page of a shared object while a worker thread samples
//! the same address. Each unmap publishes a remote shootdown; with `s210-tlb-late-ack=1` armed,
//! the target delays its acknowledgement past the 100 ms diagnostic bound. The kernel must keep
//! the sequence published, wait for the late acknowledgement and complete the round; a stale
//! read or the historical timeout line fails the case.

#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, map, prot};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys;

entry!(main);

const PAGE: usize = 4096;
const MAP_PAGES: usize = 16;
const TLB_ROUNDS: u32 = 8;
/// Bounded handshake budget; a spin count, not a wall-clock claim.
const POLL_LIMIT: u32 = 20_000_000;
const VALUE_LOW: u64 = 0x1111_1111_1111_1111;
const VALUE_HIGH: u64 = 0x2222_2222_2222_2222;

/// Address the worker samples (published before the thread starts).
static MAP_ADDR: AtomicUsize = AtomicUsize::new(0);
/// Remap round the controller has published.
static GO: AtomicU32 = AtomicU32::new(0);
/// Last round the worker finished.
static DONE: AtomicU32 = AtomicU32::new(0);
/// Last value the worker observed.
static SEEN: AtomicU64 = AtomicU64::new(0);
/// Controller is done; the worker exits.
static STOP: AtomicU32 = AtomicU32::new(0);
/// The worker has left its sampling loop.
static WORKER_DONE: AtomicU32 = AtomicU32::new(0);
/// A worker reported a failure.
static FAILED: AtomicU32 = AtomicU32::new(0);
/// Stale reads observed during the remap rounds.
static TLB_STALE: AtomicU32 = AtomicU32::new(0);
/// A sibling thread writes this page continuously while the controller forks.
static FORK_WRITES: AtomicU32 = AtomicU32::new(0);
/// Controller finished the fork; the writing sibling exits.
static FORK_STOP: AtomicU32 = AtomicU32::new(0);
/// The writing sibling has exited.
static FORK_DONE: AtomicU32 = AtomicU32::new(0);

fn fail(message: &str) -> i32 {
    println!("smp-tlb-shim: fail {message}");
    1
}

fn memobj_create(len: usize) -> Result<Handle, Errno> {
    // SAFETY: MEMOBJ_CREATE takes scalar arguments only; 0 selects the anonymous eager object.
    let value = Errno::from_ret(unsafe { sys::syscall2(Syscall::MEMOBJ_CREATE as usize, len, 0) })?;
    u32::try_from(value).map(Handle).map_err(|_| Errno::EINVAL)
}

fn map_shared(
    object: Handle,
    offset: usize,
    address: usize,
    len: usize,
    fixed: bool,
) -> Result<usize, Errno> {
    let flags = if fixed { map::FIXED } else { 0 } | map::SHARED;
    sys::map_object_in(
        Handle::SELF_PROC,
        object,
        offset,
        address,
        len,
        prot::READ | prot::WRITE,
        flags,
    )
}

fn read_word(address: usize) -> u64 {
    // SAFETY: the caller passes an address inside the shared mapping; the GO/DONE handshake keeps
    // the controller from remapping it while the worker samples it.
    unsafe { core::ptr::read_volatile(address as *const u64) }
}

fn write_word(address: usize, value: u64) {
    // SAFETY: as in `read_word`; the mapping is writable.
    unsafe {
        core::ptr::write_volatile(address as *mut u64, value);
    }
}

fn wait_round(round: u32) -> Result<(), Errno> {
    let mut spins = 0u32;
    while DONE.load(Ordering::Acquire) != round {
        if FAILED.load(Ordering::Acquire) != 0 {
            println!("smp-tlb-shim: controller observed worker failure");
            return Err(Errno::EIO);
        }
        sys::yield_now();
        spins = spins.saturating_add(1);
        if spins > POLL_LIMIT {
            println!("smp-tlb-shim: sample timeout round={round}");
            return Err(Errno::ETIMEDOUT);
        }
    }
    Ok(())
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
        SEEN.store(read_word(address), Ordering::Release);
        DONE.store(round, Ordering::Release);
        last = round;
    }
    WORKER_DONE.store(1, Ordering::Release);
    sys::thread_exit(0)
}

extern "C" fn cow_writer(_arg: usize) -> ! {
    while FORK_STOP.load(Ordering::Acquire) == 0 {
        FORK_WRITES.fetch_add(1, Ordering::Relaxed);
    }
    FORK_DONE.store(1, Ordering::Release);
    sys::thread_exit(0)
}

/// Fork while a sibling continuously writes a private page. The fork write-protects the parent
/// page and must publish that invalidation without holding the address-space lock across the
/// shootdown: the sibling takes a COW fault and would otherwise spin for the lock with IRQs
/// masked, unable to acknowledge the SGI.
fn fork_cow_round() -> Result<(), Errno> {
    let stack = sys::map_anonymous(MAP_PAGES.saturating_mul(PAGE))?;
    let stack_top = stack.saturating_add(MAP_PAGES.saturating_mul(PAGE));
    let _handle = sys::thread_create(
        Handle::SELF_PROC,
        cow_writer as *const () as usize,
        stack_top,
        0,
    )?;
    let mut waits = 0u32;
    while FORK_WRITES.load(Ordering::Acquire) == 0 {
        sys::yield_now();
        waits = waits.saturating_add(1);
        if waits > POLL_LIMIT {
            return Err(Errno::ETIMEDOUT);
        }
    }
    sys::nanosleep(20_000_000)?;
    let child = sys::proc_fork(Handle::SELF_PROC)?;
    FORK_STOP.store(1, Ordering::Release);
    waits = 0;
    while FORK_DONE.load(Ordering::Acquire) == 0 {
        sys::yield_now();
        waits = waits.saturating_add(1);
        if waits > POLL_LIMIT {
            return Err(Errno::ETIMEDOUT);
        }
    }
    sys::handle_close(child)?;
    Ok(())
}

fn start_worker() -> Result<(), Errno> {
    let stack = sys::map_anonymous(MAP_PAGES.saturating_mul(PAGE))?;
    let stack_top = stack.saturating_add(MAP_PAGES.saturating_mul(PAGE));
    let _handle = sys::thread_create(
        Handle::SELF_PROC,
        worker as *const () as usize,
        stack_top,
        0,
    )?;
    Ok(())
}

fn remap_round(object: Handle, sampled: usize, round: u32) -> Result<(), Errno> {
    let (offset, want) = if round % 2 == 1 {
        (PAGE, VALUE_HIGH)
    } else {
        (0, VALUE_LOW)
    };
    sys::unmap(Handle::SELF_PROC, sampled, PAGE)?;
    let address = map_shared(object, offset, sampled, PAGE, true)?;
    if address != sampled {
        return Err(Errno::EIO);
    }
    GO.store(round, Ordering::Release);
    wait_round(round)?;
    let observed = SEEN.load(Ordering::Acquire);
    if observed != want {
        TLB_STALE.fetch_add(1, Ordering::Relaxed);
        println!("smp-tlb-shim: stale round={round} seen={observed:#x} want={want:#x}");
    }
    Ok(())
}

fn main(_args: raven_rt::Args) -> i32 {
    let object = match memobj_create(2usize.saturating_mul(PAGE)) {
        Ok(object) => object,
        Err(error) => {
            println!("smp-tlb-shim: memobj failed errno={}", error.0);
            return 1;
        }
    };
    let sampled = match map_shared(object, 0, 0, 2usize.saturating_mul(PAGE), false) {
        Ok(address) => address,
        Err(error) => {
            println!("smp-tlb-shim: map failed errno={}", error.0);
            return 1;
        }
    };
    let keep = match map_shared(object, 0, 0, 2usize.saturating_mul(PAGE), false) {
        Ok(address) => address,
        Err(error) => {
            println!("smp-tlb-shim: alias map failed errno={}", error.0);
            return 1;
        }
    };
    if sampled == keep {
        return fail("alias");
    }
    write_word(sampled, VALUE_LOW);
    write_word(sampled.saturating_add(PAGE), VALUE_HIGH);
    MAP_ADDR.store(sampled, Ordering::Release);
    println!("smp-tlb-shim: map={sampled:#x} alias={keep:#x}");

    if let Err(error) = start_worker() {
        println!("smp-tlb-shim: thread create failed errno={}", error.0);
        return 1;
    }

    let mut round = 1u32;
    while round <= TLB_ROUNDS {
        if let Err(error) = remap_round(object, sampled, round) {
            println!("smp-tlb-shim: round {round} failed errno={}", error.0);
            return 1;
        }
        round = round.saturating_add(1);
    }

    STOP.store(1, Ordering::Release);
    GO.store(TLB_ROUNDS.saturating_add(1), Ordering::Release);
    let mut spins = 0u32;
    while WORKER_DONE.load(Ordering::Acquire) == 0 {
        if spins > POLL_LIMIT {
            return fail("worker join");
        }
        sys::yield_now();
        spins = spins.saturating_add(1);
    }

    let _ = sys::unmap(Handle::SELF_PROC, sampled, PAGE);
    let _ = sys::unmap(Handle::SELF_PROC, keep, 2usize.saturating_mul(PAGE));
    let _ = sys::handle_close(object);

    if let Err(error) = fork_cow_round() {
        println!("smp-tlb-shim: fork cow failed errno={}", error.0);
        return 1;
    }
    println!(
        "smp-tlb-shim: fork-cow writes={}",
        FORK_WRITES.load(Ordering::Acquire)
    );

    let stale = TLB_STALE.load(Ordering::Acquire);
    println!("smp-tlb-shim: summary waiters=2 tlb_rounds={TLB_ROUNDS} tlb_stale={stale}");
    if stale != 0 || FAILED.load(Ordering::Acquire) != 0 {
        return fail("stress");
    }
    println!("smp-tlb-shim: ok");
    0
}
