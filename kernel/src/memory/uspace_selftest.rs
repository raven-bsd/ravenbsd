// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `aspace-selftest=1`: address-space fault-resolution contract on live objects.
//!
//! Runs after the frame allocator, paging and the scheduler are up and before `/init` exists.
//! It drives [`UserAddressSpace::handle_fault`] directly with the exact page-table states the
//! hardware produces, so the contract is checked without needing a race:
//!
//! * a write fault on a page whose leaf already grants write is a stale CPU translation, not a
//!   permission violation: the handler must report the access retryable and must not remap or
//!   copy the frame (NetBSD `uvm_fault` returns to the retry loop when the pmap satisfies the
//!   access; FreeBSD `vm_fault` returns `0` for an already-mapped page);
//! * a write fault on a VMA without write permission stays `EFAULT` (a real protection fault);
//! * a write fault on an absent page stays `EFAULT` (no mapping to satisfy it).

use raven_abi::errno::Errno;
use raven_abi::types::prot;
use raven_rmm::VirtAddr;
use raven_vma::PAGE_SIZE;

use crate::kprintln;
use crate::memory::aspace::AddressSpace;
use crate::memory::uspace::{FaultError, UserAddressSpace};

/// Test base inside the user range, far below the image, mmap and stack windows.
const BASE: u64 = 0x0000_0000_2100_0000;
/// Base of the read-only and absent-page cases.
const RO_BASE: u64 = 0x0000_0000_2200_0000;
const ABSENT_BASE: u64 = 0x0000_0000_2300_0000;

/// Run the address-space selftest; exits QEMU on the first failed step.
pub fn run() {
    let free_before = crate::memory::frame::stats().free_bytes;
    match check() {
        Ok(()) => {}
        Err(step) => fail(step),
    }
    let free_after = crate::memory::frame::stats().free_bytes;
    if free_after != free_before {
        kprintln!(
            "selftest: uspace frame balance before={free_before} after={free_after}"
        );
        fail(30);
    }
    kprintln!(
        "selftest: uspace ok stale=retry frame=kept ro-vma=EFAULT absent=EFAULT free={free_after}"
    );
}

fn check() -> Result<(), u8> {
    let aspace = AddressSpace::new().map_err(|_| 1)?;
    let mut space = UserAddressSpace::new(aspace);
    space
        .map_anonymous(BASE, PAGE_SIZE, (prot::READ | prot::WRITE) as u8)
        .map_err(|_| 2)?;

    let physical = translate(&mut space, BASE).ok_or(3)?;
    // A resolved copy-on-write fault leaves the leaf writable; the second write fault on the
    // same page is then a stale translation the handler must clear and retry.
    space.handle_fault(BASE, true).map_err(|_| 4)?;
    let writable = translate(&mut space, BASE).ok_or(5)?;
    if writable != physical {
        // The first fault must only change the leaf flags, never remap the frame.
        return Err(6);
    }
    match space.handle_fault(BASE, true) {
        Ok(()) => {}
        Err(FaultError::Errno(Errno::EFAULT)) => return Err(7),
        Err(_) => return Err(8),
    }
    if translate(&mut space, BASE) != Some(physical) {
        // A stale-translation resolution must not allocate, copy or remap anything.
        return Err(9);
    }

    space
        .map_anonymous(RO_BASE, PAGE_SIZE, prot::READ as u8)
        .map_err(|_| 10)?;
    match space.handle_fault(RO_BASE, true) {
        Err(FaultError::Errno(Errno::EFAULT)) => {}
        _ => return Err(11),
    }

    match space.handle_fault(ABSENT_BASE, true) {
        Err(FaultError::Errno(Errno::EFAULT)) => {}
        _ => return Err(12),
    }
    Ok(())
}

/// Leaf physical address for `address`, if the page tables map it.
fn translate(space: &mut UserAddressSpace, address: u64) -> Option<u64> {
    let virt = VirtAddr::new(address)?;
    let mut mapper = space.mapper().ok()?;
    mapper.translate(virt).map(|(physical, _, _)| physical.0)
}

fn fail(step: u8) -> ! {
    kprintln!("selftest: uspace failed step={step}");
    crate::boot::exit_qemu(0x11);
}
