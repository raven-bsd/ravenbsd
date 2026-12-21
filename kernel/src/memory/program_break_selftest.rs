// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `programbreak-selftest=1`: exercise the kernel-side process break on live objects.
//!
//! The selftest runs after the frame allocator, paging, heap and scheduler are up and before any
//! user process exists. It drives the throw-away address-space adapter (page-rounded growth,
//! zero-filled writable pages, page-granular shrink, collision, failure atomicity, isolation and
//! frame balance) and then the actual process paths a break touches:
//!
//! * `process::new_forked_process` (NetBSD `uvmspace_fork`): the child inherits the parent's
//!   break and cloned heap, and each side moves its own break independently;
//! * `process::exec::replace_image_from_user` (NetBSD `kern_exec.c` `vm_daddr`/`vm_dsize`): the
//!   replaced image resets the break to the new main-image end.
//!
//! The exec case loads the real `/init` image into a process address space, switches to that
//! root, runs the real exec path, and restores the kernel root before returning.

use alloc::sync::Arc;
use core::sync::atomic::Ordering;

use raven_abi::errno::Errno;
use raven_abi::layout::x86_64::USER_END;
use raven_abi::types::prot;
use raven_rmm::VirtAddr;
use raven_vma::PAGE_SIZE;

use crate::kprintln;
use crate::memory::aspace::AddressSpace;
use crate::memory::frame;
use crate::memory::paging;
use crate::memory::program_break::{BreakAction, ProgramBreak, checked_round_page};
use crate::memory::uspace::{self, UserAddressSpace};
use crate::process::{self, Process, ProcessState};

/// A page-aligned test base inside the user range, far from the init image and the stack.
const BASE: u64 = 0x0000_0000_2000_0000;
/// Where the fork case lays out its heap.
const FORK_BASE: u64 = 0x0000_0000_2800_0000;
/// Where the exec case stages the `/init` file image in the caller's address space.
const IMAGE_BASE: u64 = 0x0000_0000_3000_0000;

/// Run the break selftest; exits QEMU on the first failed step.
pub fn run() {
    adapter_check();
    let free_before = frame::stats().free_bytes;
    if let Err(step) = fork_check() {
        fail(step);
    }
    if let Err(step) = exec_check() {
        fail(step);
    }
    let free_after = frame::stats().free_bytes;
    if free_after < free_before {
        kprintln!(
            "selftest: programbreak process frame balance before={free_before} after={free_after}"
        );
        fail(70);
    }
    kprintln!(
        "selftest: programbreak ok base={BASE:#x} fork=ok exec=ok free_before={free_before} free_after={free_after}"
    );
}

/// The adapter-level checks on a fresh address space.
fn adapter_check() {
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

    // Bounds and limits are rejected before any mapping work. The byte-exact edge matters:
    // `base - 1` rounds up to `base`, so a rounded comparison would accept a break below base.
    if state.plan(state.base().saturating_sub(1), u64::MAX) != Err(Errno::EINVAL) {
        fail(21);
    }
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
        "selftest: programbreak adapter ok base={BASE:#x} grow={grow_to:#x} keep={keep:#x} pages={pages}"
    );
}

/// Actual `PROC_FORK` path: the child inherits and then moves its own break.
fn fork_check() -> Result<(), i32> {
    let parent = process::new_empty_process().map_err(|_| 30)?;
    let established = FORK_BASE.saturating_add(PAGE_SIZE.saturating_mul(2));
    let grown = FORK_BASE.saturating_add(PAGE_SIZE.saturating_mul(4));
    parent.set_program_break(established).map_err(|_| 31)?;
    parent.set_program_break(grown).map_err(|_| 32)?;
    if parent.program_break() != grown {
        return Err(33);
    }

    let child = process::new_forked_process(&parent).map_err(|_| 34)?;
    if child.program_break() != parent.program_break() {
        return Err(35);
    }

    let child_grown = FORK_BASE.saturating_add(PAGE_SIZE.saturating_mul(5));
    child.set_program_break(child_grown).map_err(|_| 36)?;
    if parent.program_break() != grown || child.program_break() != child_grown {
        return Err(37);
    }

    let parent_grown = FORK_BASE.saturating_add(PAGE_SIZE.saturating_mul(6));
    parent.set_program_break(parent_grown).map_err(|_| 38)?;
    if child.program_break() != child_grown || parent.program_break() != parent_grown {
        return Err(39);
    }

    let parent_root = parent
        .address_space
        .lock()
        .as_ref()
        .map(|space| space.root().0);
    let child_root = child
        .address_space
        .lock()
        .as_ref()
        .map(|space| space.root().0);
    let distinct = parent_root.is_some() && child_root.is_some() && parent_root != child_root;
    if !distinct {
        return Err(40);
    }

    release_process(&child);
    release_process(&parent);
    Ok(())
}

/// Actual `PROC_EXEC` path: the replaced image resets the break to the new main-image end.
fn exec_check() -> Result<(), i32> {
    let entry = crate::initfs::lookup("/init").ok_or(50)?;
    let data = entry.data;
    let image_len = data.len() as u64;
    if image_len == 0 {
        return Err(51);
    }
    let rounded = checked_round_page(image_len).ok_or(52)?;
    let caller = process::new_empty_process().map_err(|_| 53)?;

    // Stage the ELF file bytes in the caller's address space so the exec copy path reads a real
    // user range through the active root.
    {
        let mut slot = caller.address_space.lock();
        let space = slot.as_mut().ok_or(54)?;
        space
            .map_anonymous(IMAGE_BASE, rounded, (prot::READ | prot::WRITE) as u8)
            .map_err(|_| 55)?;
        let mut mapper = space.mapper().map_err(|_| 56)?;
        let mut copied = 0u64;
        let pages = rounded / PAGE_SIZE;
        for page in 0..pages {
            let address = IMAGE_BASE.saturating_add(page.saturating_mul(PAGE_SIZE));
            let virt = VirtAddr::new(address).ok_or(57)?;
            let (physical, _, _) = mapper.translate(virt).ok_or(58)?;
            let destination = frame::phys_to_virt(frame::PhysAddr(physical.0));
            if destination.is_null() {
                return Err(59);
            }
            let offset = usize::try_from(copied).map_err(|_| 60)?;
            let remaining = data.len().saturating_sub(offset);
            let page_bytes = usize::try_from(PAGE_SIZE).map_err(|_| 61)?;
            let chunk = remaining.min(page_bytes);
            if chunk != 0 {
                // SAFETY: `destination` is a whole frame mapped through the HHDM and owned by
                // this address space; `offset + chunk` stays inside the initfs image slice.
                unsafe {
                    core::ptr::copy_nonoverlapping(data.as_ptr().add(offset), destination, chunk);
                }
            }
            copied = copied.saturating_add(chunk as u64);
        }
    }

    *caller.state.lock() = ProcessState::Running;
    caller.threads.store(1, Ordering::Release);
    let root = caller
        .address_space
        .lock()
        .as_ref()
        .map(|space| space.root().0)
        .ok_or(62)?;
    // SAFETY: `root` is the live root of `caller`'s address space; the kernel stack and code are
    // mapped in the kernel half of every root, so the switch cannot fault this path.
    unsafe {
        uspace::activate_user_root(root, 0);
    }
    let result = process::exec::replace_image_from_user(
        &caller,
        data,
        IMAGE_BASE,
        image_len,
        b"/init",
        &[],
        &[],
        &process::exec::ExecCloses::default(),
        b"/",
    );

    // Always return to the kernel root before touching or dropping the process: on success the
    // exec installed a new root and on failure the staged root is still active.
    let kernel_root = paging::kernel_root().ok_or(63)?;
    // SAFETY: `kernel_root` is the kernel page-table root published at boot.
    unsafe {
        uspace::activate_user_root(kernel_root.0, 0);
    }
    if let Some(thread) = crate::sched::current_thread() {
        // SAFETY: this is the current thread; the store keeps its cached root in step with the
        // active CR3 after the temporary user-root switch.
        unsafe {
            let raw = Arc::as_ptr(&thread).cast_mut();
            (*raw).cr3 = kernel_root.0;
        }
    }
    result.map_err(|_| 64)?;

    // The new main image is the highest mapping below the interpreter window; the stack, sigcode
    // and capture window sit above it.
    let expected = {
        let slot = caller.address_space.lock();
        let space = slot.as_ref().ok_or(65)?;
        space
            .vmas()
            .iter()
            .filter(|vma| vma.end() <= crate::memory::aslr::INTERP_BASE)
            .map(|vma| vma.end())
            .max()
            .ok_or(66)?
    };
    let expected = checked_round_page(expected).ok_or(67)?;
    if caller.program_break() != expected {
        return Err(68);
    }

    release_process(&caller);
    Ok(())
}

/// Break the self-process handle cycle and release the address space, like process teardown.
///
/// `install_initial` stores `Object::Process(Arc::clone(process))` in the process's own handle
/// table, so dropping the last external `Arc` alone would leave the process and its address space
/// alive. Replacing the table and taking the address space releases both.
fn release_process(process: &Arc<Process>) {
    process::unregister_pid(process.id);
    *process.handles.lock() = raven_handles::HandleTable::new();
    drop(process.address_space.lock().take());
}

fn fail(step: i32) -> ! {
    kprintln!("selftest: programbreak failed step={step}");
    crate::boot::exit_qemu(0x11)
}
