// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S957 x86 TLB shootdown cost fixture.
//!
//! Three user readers keep the shared address-space root live on other CPUs while the
//! controller changes the protection of a one-page and an eight-page range. Every `protect`
//! publishes a targeted shootdown, so the `s957-tlb-cost` kernel row records the selected
//! peers, the IPI/NMI delivery split and the completion wait on a real SMP guest.
//!
//! The fixture never yields inside a reader's sampling loop: a context switch may reload CR3
//! and flush the TLB, which would hide a missing shootdown.

#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, prot};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys;

entry!(main);

const PAGE: usize = 4096;
/// Reader threads on other CPUs; their CPUs are the shootdown target set.
const WORKERS: usize = 3;
/// Reader stack.
const STACK_PAGES: usize = 16;
/// One-page and multi-page round counts. Each round issues two protect calls, so the guest
/// receipt carries 64 rows of each page count.
const ONE_PAGE_ROUNDS: u32 = 32;
const MULTI_PAGES: usize = 8;
const MULTI_ROUNDS: u32 = 32;
/// Bounded handshake budget; a spin count, not a wall-clock claim.
const POLL_LIMIT: u32 = 50_000_000;
/// Let the scheduler place the readers before the first measurement round.
const SETTLE_NS: u64 = 20_000_000;
const VALUE: u64 = 0x5957_5957_5957_5957;

/// Address the readers sample and the controller protects.
static MAP_ADDR: AtomicUsize = AtomicUsize::new(0);
/// Readers that have entered their sampling loop.
static READY: AtomicU32 = AtomicU32::new(0);
/// Controller is done; the readers exit.
static STOP: AtomicU32 = AtomicU32::new(0);
/// Readers that have left the sampling loop.
static WORKER_DONE: AtomicU32 = AtomicU32::new(0);

fn fail(message: &str) -> i32 {
    println!("tlb-cost-x86: fail {message}");
    1
}

fn protect(address: usize, len: usize, protection: usize) -> Result<(), Errno> {
    // SAFETY: the register convention is the S24 ABI; the kernel validates the process handle,
    // the range and the protection bits.
    Errno::from_ret(unsafe {
        sys::syscall6(
            Syscall::PROTECT as usize,
            Handle::SELF_PROC.0 as usize,
            address,
            len,
            protection,
            0,
            0,
        )
    })
    .map(|_| ())
}

extern "C" fn reader(_arg: usize) -> ! {
    let address = MAP_ADDR.load(Ordering::Acquire);
    READY.fetch_add(1, Ordering::Release);
    while STOP.load(Ordering::Acquire) == 0 {
        // SAFETY: the address is the controller's live mapping; the mapping stays readable for
        // the whole run and the reader only reads one aligned word.
        unsafe {
            core::ptr::read_volatile(address as *const u64);
        }
        core::hint::spin_loop();
    }
    WORKER_DONE.fetch_add(1, Ordering::Release);
    sys::thread_exit(0)
}

fn start_reader() -> Result<(), Errno> {
    let stack = sys::map_anonymous(STACK_PAGES.saturating_mul(PAGE))?;
    let stack_top = stack.saturating_add(STACK_PAGES.saturating_mul(PAGE));
    let _handle = sys::thread_create(
        Handle::SELF_PROC,
        reader as *const () as usize,
        stack_top,
        0,
    )?;
    Ok(())
}

fn one_page_rounds(address: usize) -> Result<(), &'static str> {
    let mut round = 0u32;
    while round < ONE_PAGE_ROUNDS {
        protect(address, PAGE, prot::READ).map_err(|_| "one-page read-only protect")?;
        protect(address, PAGE, prot::READ | prot::WRITE)
            .map_err(|_| "one-page read-write protect")?;
        round = round.saturating_add(1);
    }
    Ok(())
}

fn multi_page_rounds(address: usize) -> Result<(), &'static str> {
    let len = MULTI_PAGES.saturating_mul(PAGE);
    let mut round = 0u32;
    while round < MULTI_ROUNDS {
        protect(address, len, prot::READ).map_err(|_| "multi-page read-only protect")?;
        protect(address, len, prot::READ | prot::WRITE)
            .map_err(|_| "multi-page read-write protect")?;
        round = round.saturating_add(1);
    }
    Ok(())
}

fn main(_args: raven_rt::Args) -> i32 {
    let address = match sys::map_anonymous(MULTI_PAGES.saturating_mul(PAGE)) {
        Ok(address) => address,
        Err(error) => {
            println!("tlb-cost-x86: map failed errno={}", error.0);
            return 1;
        }
    };
    let mut page = 0usize;
    while page < MULTI_PAGES {
        let target = address.saturating_add(page.saturating_mul(PAGE));
        // SAFETY: the anonymous mapping is writable and covers MULTI_PAGES pages.
        unsafe {
            core::ptr::write_volatile(target as *mut u64, VALUE);
        }
        page = page.saturating_add(1);
    }
    MAP_ADDR.store(address, Ordering::Release);

    let mut started = 0usize;
    while started < WORKERS {
        if let Err(error) = start_reader() {
            println!("tlb-cost-x86: thread create failed errno={}", error.0);
            return 1;
        }
        started = started.saturating_add(1);
    }
    let mut spins = 0u32;
    while READY.load(Ordering::Acquire) < WORKERS as u32 {
        if spins > POLL_LIMIT {
            return fail("reader readiness");
        }
        sys::yield_now();
        spins = spins.saturating_add(1);
    }
    if let Err(error) = sys::nanosleep(SETTLE_NS) {
        println!("tlb-cost-x86: settle failed errno={}", error.0);
        return 1;
    }

    if let Err(message) = one_page_rounds(address) {
        return fail(message);
    }
    if let Err(message) = multi_page_rounds(address) {
        return fail(message);
    }

    STOP.store(1, Ordering::Release);
    let mut spins = 0u32;
    while WORKER_DONE.load(Ordering::Acquire) < WORKERS as u32 {
        if spins > POLL_LIMIT {
            return fail("reader join");
        }
        sys::yield_now();
        spins = spins.saturating_add(1);
    }

    println!(
        "tlb-cost-x86: rounds one={} multi={} pages={MULTI_PAGES} ok",
        ONE_PAGE_ROUNDS.saturating_mul(2),
        MULTI_ROUNDS.saturating_mul(2)
    );
    0
}
