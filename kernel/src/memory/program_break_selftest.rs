// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `programbreak-selftest=1`: exercise the kernel-side process break on a live address space.
//!
//! The selftest runs after the frame allocator, paging, heap and scheduler are up and before any
//! user process exists, so it can build a throw-away `UserAddressSpace` and drive the same
//! `ProgramBreak` + `UserAddressSpace::set_break` path a future `brk` syscall will use. It checks
//! page-rounded growth, zero-filled writable pages, page-granular shrink, the collision path
//! (`ENOMEM`) with the break unchanged on failure, the bounds/limit errors, instance isolation
//! and the lifecycle drop that returns every frame.

use raven_abi::errno::Errno;
use raven_abi::layout::x86_64::USER_END;
use raven_abi::types::prot;
use raven_rmm::VirtAddr;
use raven_vma::PAGE_SIZE;

use crate::kprintln;
use crate::memory::aspace::AddressSpace;
use crate::memory::frame;
use crate::memory::program_break::{BreakAction, ProgramBreak};
use crate::memory::uspace::UserAddressSpace;

/// A page-aligned test base inside the user range, far from the init image and the stack.
const BASE: u64 = 0x0000_0000_2000_0000;

/// Run the break selftest; exits QEMU on the first failed step.
pub fn run() {
    let free_before = frame::stats().free_bytes;
    let aspace = match AddressSpace::new() {
        Ok(aspace) => aspace,
        Err(_) => fail(1),
    };
    let mut space = UserAddressSpace::new(aspace);
    let mut state = ProgramBreak::new(BASE);
    if state.base() != BASE || state.current() != BASE {
        fail(2);
    }

    // Growth: four pages because the byte-exact request crosses the third page boundary.
    let grow_to = BASE
        .saturating_add(PAGE_SIZE.saturating_mul(3))
        .saturating_add(5);
    let change = match state.plan(grow_to, u64::MAX) {
        Ok(change) => change,
        Err(_) => fail(3),
    };
    if change.action()
        != (BreakAction::Grow {
            start: BASE,
            len: PAGE_SIZE.saturating_mul(4),
        })
    {
        fail(4);
    }
    if space.set_break(change).is_err() {
        fail(5);
    }
    state.commit(change);
    if state.current() != grow_to || space.mapped_pages() != 4 {
        fail(6);
    }
    for page in 0..4u64 {
        let address = BASE.saturating_add(page.saturating_mul(PAGE_SIZE));
        let Some(virt) = VirtAddr::new(address) else {
            fail(7);
        };
        let Some((physical, flags, _)) =
            space.mapper().ok().and_then(|mut map| map.translate(virt))
        else {
            fail(8);
        };
        if !flags.is_user() || !flags.is_writable() {
            fail(9);
        }
        let word = frame::phys_to_virt(frame::PhysAddr(physical.0)).cast::<u64>();
        if word.is_null() {
            fail(10);
        }
        // SAFETY: `word` is an aligned word inside a whole frame mapped through the HHDM; the
        // frame is owned by this address space and stays alive until `space` is dropped.
        let value = unsafe { core::ptr::read_volatile(word) };
        if value != 0 {
            fail(11);
        }
    }

    // Shrink: release three of the four pages and keep the first one.
    let keep = BASE.saturating_add(PAGE_SIZE);
    let change = match state.plan(keep, u64::MAX) {
        Ok(change) => change,
        Err(_) => fail(12),
    };
    let deferred = match space.set_break(change) {
        Ok(Some(deferred)) => deferred,
        _ => fail(13),
    };
    if !deferred.finish() {
        fail(14);
    }
    state.commit(change);
    let first = match VirtAddr::new(BASE) {
        Some(virt) => virt,
        None => fail(15),
    };
    let released = match VirtAddr::new(keep) {
        Some(virt) => virt,
        None => fail(15),
    };
    let first_mapped = space
        .mapper()
        .ok()
        .and_then(|mut map| map.translate(first))
        .is_some();
    let released_mapped = space
        .mapper()
        .ok()
        .and_then(|mut map| map.translate(released))
        .is_some();
    if !first_mapped || released_mapped || space.mapped_pages() != 1 {
        fail(16);
    }

    // A foreign mapping exactly at the break edge makes the next growth collide. The failed
    // grow must report ENOMEM, leave the break unchanged and keep the foreign page.
    let edge = state.mapped_end();
    if space
        .map_anonymous(edge, PAGE_SIZE, (prot::READ | prot::WRITE) as u8)
        .is_err()
    {
        fail(17);
    }
    let change = match state.plan(edge.saturating_add(PAGE_SIZE), u64::MAX) {
        Ok(change) => change,
        Err(_) => fail(18),
    };
    if !matches!(space.set_break(change), Err(Errno::ENOMEM)) {
        fail(19);
    }
    if state.current() != keep || space.mapped_pages() != 2 {
        fail(20);
    }

    // Bounds and limits are rejected before any mapping work.
    if state.plan(state.base().saturating_sub(PAGE_SIZE), u64::MAX) != Err(Errno::EINVAL) {
        fail(21);
    }
    if state.plan(0, u64::MAX) != Err(Errno::ENOMEM) {
        fail(22);
    }
    if state.plan(USER_END.saturating_add(PAGE_SIZE), u64::MAX) != Err(Errno::ENOMEM) {
        fail(23);
    }
    let limit = PAGE_SIZE.saturating_mul(2);
    if state.plan(BASE.saturating_add(limit).saturating_add(PAGE_SIZE), limit) != Err(Errno::ENOMEM)
    {
        fail(24);
    }

    // Instances do not share state; the second one still queries its own base.
    let other = ProgramBreak::new(BASE);
    if other.current() != BASE || other.current() == state.current() {
        fail(25);
    }

    let pages = space.mapped_pages();
    drop(space);
    let free_after = frame::stats().free_bytes;
    if free_after < free_before {
        kprintln!("selftest: programbreak frame balance before={free_before} after={free_after}");
        fail(26);
    }
    kprintln!(
        "selftest: programbreak ok base={BASE:#x} grow={grow_to:#x} keep={keep:#x} pages={pages} free_before={free_before} free_after={free_after}"
    );
}

fn fail(step: u32) -> ! {
    kprintln!("selftest: programbreak failed step={step}");
    crate::boot::exit_qemu(0x11)
}
