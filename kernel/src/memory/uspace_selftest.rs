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
use crate::process::handle::MemObject;

/// Test base inside the user range, far below the image, mmap and stack windows.
const BASE: u64 = 0x0000_0000_2100_0000;
/// Base of the read-only and absent-page cases.
const RO_BASE: u64 = 0x0000_0000_2200_0000;
const ABSENT_BASE: u64 = 0x0000_0000_2300_0000;
/// Whole-window base for the absolute-page shared-futex identity check.
const FUTEX_BASE: u64 = 0x0000_0000_2400_0000;
/// Overlapping one-page alias in the same object, at absolute page one.
const FUTEX_ALIAS: u64 = 0x0000_0000_2500_0000;

/// Run the address-space selftest; exits QEMU on the first failed step.
pub fn run() {
    let free_before = crate::memory::frame::stats().free_bytes;
    match check() {
        Ok(()) => {}
        Err(step) => fail(step),
    }
    let free_after = crate::memory::frame::stats().free_bytes;
    if free_after != free_before {
        kprintln!("selftest: uspace frame balance before={free_before} after={free_after}");
        fail(30);
    }
    kprintln!(
        "selftest: uspace ok stale=retry frame=kept ro-vma=EFAULT absent=EFAULT futex=absolute free={free_after}"
    );
}

fn check() -> Result<(), u8> {
    let aspace = AddressSpace::new().map_err(|_| 1)?;
    let mut space = UserAddressSpace::new(aspace);
    space
        .map_anonymous(BASE, PAGE_SIZE, (prot::READ | prot::WRITE) as u8)
        .map_err(|_| 2)?;

    let physical = translate(&mut space, BASE).ok_or(3)?;
    // `map_anonymous` maps the page writable, so this write fault is exactly the state a stale
    // CPU translation produces: the leaf grants write and the access still faulted. The handler
    // must clear the translation and report the access retryable, never a fault error.
    space
        .handle_fault(BASE, raven_pager::FaultAccess::Write)
        .map_err(|_| 4)?;
    if translate(&mut space, BASE) != Some(physical) {
        // Resolving a stale translation must not allocate, copy or remap the frame.
        return Err(5);
    }
    match space.handle_fault(BASE, raven_pager::FaultAccess::Write) {
        Ok(()) => {}
        Err(FaultError::Errno(Errno::EFAULT)) => return Err(6),
        Err(_) => return Err(7),
    }

    space
        .map_anonymous(RO_BASE, PAGE_SIZE, prot::READ as u8)
        .map_err(|_| 10)?;
    match space.handle_fault(RO_BASE, raven_pager::FaultAccess::Write) {
        Err(FaultError::Errno(Errno::EFAULT)) => {}
        _ => return Err(11),
    }

    match space.handle_fault(ABSENT_BASE, raven_pager::FaultAccess::Write) {
        Err(FaultError::Errno(Errno::EFAULT)) => {}
        _ => return Err(12),
    }
    futex_identity(&mut space)?;
    Ok(())
}

/// Absolute page offset is the shared-futex key, not the window start.
///
/// Two mappings of one object overlap on absolute page one. The whole two-page window starts at
/// object offset zero; the alias maps only page one at its absolute offset. Their futex keys
/// must be identical `(object, page * PAGE)`. A private alias of the same page must not take a
/// shared key.
fn futex_identity(space: &mut UserAddressSpace) -> Result<(), u8> {
    let readable = (prot::READ | prot::WRITE) as u8;
    let object = MemObject::new(2).map_err(|_| 20)?;
    space
        .map_memobj(
            FUTEX_BASE,
            2 * PAGE_SIZE,
            0,
            readable,
            readable,
            object.clone(),
            true,
            None,
        )
        .map_err(|_| 21)?;
    space
        .map_memobj(
            FUTEX_ALIAS,
            PAGE_SIZE,
            PAGE_SIZE,
            readable,
            readable,
            object.clone(),
            true,
            None,
        )
        .map_err(|_| 22)?;
    let whole = space
        .shared_futex_key(FUTEX_BASE + PAGE_SIZE)
        .map_err(|_| 23)?
        .ok_or(24)?;
    let alias = space
        .shared_futex_key(FUTEX_ALIAS)
        .map_err(|_| 25)?
        .ok_or(26)?;
    if whole != alias {
        return Err(27);
    }
    space
        .map_memobj(
            FUTEX_ALIAS + PAGE_SIZE,
            PAGE_SIZE,
            PAGE_SIZE,
            readable,
            readable,
            object,
            false,
            None,
        )
        .map_err(|_| 28)?;
    if space
        .shared_futex_key(FUTEX_ALIAS + PAGE_SIZE)
        .map_err(|_| 29)?
        .is_some()
    {
        return Err(30);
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
