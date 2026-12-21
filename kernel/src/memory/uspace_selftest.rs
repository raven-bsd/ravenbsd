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
//! * a private write to a resident pager page with no leaf installs a read-only source
//!   before COW; another window and the backing keep their original bytes.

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
    kprintln!("selftest: uspace ok stale=retry frame=kept ro-vma=EFAULT");
    kprintln!("selftest: absent=EFAULT futex=absolute free={free_after}");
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
    private_pager_window(&mut space)?;
    crate::syscall::file_backing::selftest::check()?;
    alias_registry()?;
    alias_unmap_registry()?;
    Ok(())
}

fn alias_registry() -> Result<(), u8> {
    use crate::memory::uspace::{forget_mem_aliases, mem_alias_count, note_mem_alias};
    const PROCESS: u64 = 0xffff_ffff;
    note_mem_alias(PROCESS, 0x1234, BASE, PAGE_SIZE);
    note_mem_alias(PROCESS, 0x1234, BASE, PAGE_SIZE);
    let count = mem_alias_count(PROCESS);
    forget_mem_aliases(PROCESS);
    if count != 1 {
        return Err(60);
    }
    kprintln!("selftest: aliases ok count={count}");
    Ok(())
}

fn alias_unmap_registry() -> Result<(), u8> {
    use crate::memory::uspace::{
        forget_mem_aliases, mem_alias_count, note_mem_alias, remove_mem_alias_range,
    };
    const PROCESS: u64 = 0xffff_fffe;
    note_mem_alias(PROCESS, 1, BASE, PAGE_SIZE);
    note_mem_alias(PROCESS, 2, BASE + 2 * PAGE_SIZE, PAGE_SIZE);
    remove_mem_alias_range(PROCESS, BASE, BASE + PAGE_SIZE);
    if mem_alias_count(PROCESS) != 1 {
        forget_mem_aliases(PROCESS);
        return Err(61);
    }
    note_mem_alias(PROCESS, 3, BASE + 4 * PAGE_SIZE, 4 * PAGE_SIZE);
    remove_mem_alias_range(PROCESS, BASE + 5 * PAGE_SIZE, BASE + 6 * PAGE_SIZE);
    if mem_alias_count(PROCESS) != 3 {
        forget_mem_aliases(PROCESS);
        return Err(62);
    }
    remove_mem_alias_range(PROCESS, BASE, BASE + 10 * PAGE_SIZE);
    if mem_alias_count(PROCESS) != 0 {
        forget_mem_aliases(PROCESS);
        return Err(63);
    }
    forget_mem_aliases(PROCESS);
    kprintln!("selftest: alias-remove ok");
    Ok(())
}

/// Populate the backing after both windows exist, leaving the second leaf absent.
///
/// The object page index is deliberately nonzero: both windows must resolve the same
/// absolute backing page, not their relative window page zero.
fn private_pager_window(space: &mut UserAddressSpace) -> Result<(), u8> {
    const FIRST: u64 = 0x2600_0000;
    const SECOND: u64 = 0x2700_0000;
    const READ_ONLY: u64 = 0x2800_0000;
    const SHARED: u64 = 0x2900_0000;
    let rw = (prot::READ | prot::WRITE) as u8;
    let pager = crate::sched::kernel_process().ok_or(40)?;
    let object = MemObject::new_paged(2, &pager).map_err(|_| 41)?;
    space
        .map_memobj(FIRST, 2 * PAGE_SIZE, 0, rw, rw, object.clone(), false, None)
        .map_err(|_| 42)?;
    for (address, protection, shared) in [
        (SECOND, rw, false),
        (READ_ONLY, prot::READ as u8, false),
        (SHARED, rw, true),
    ] {
        space
            .map_memobj(
                address,
                PAGE_SIZE,
                PAGE_SIZE,
                protection,
                protection,
                object.clone(),
                shared,
                None,
            )
            .map_err(|_| 43)?;
        if translate(space, address).is_some() {
            return Err(44);
        }
    }
    let mut fill = crate::process::handle::FillFrame::new().map_err(|_| 45)?;
    fill.prefix(32).map_err(|_| 45)?.fill(0x5a);
    object.supply_frame(1, fill, None).map_err(|_| 45)?;
    let source = object.frame_at(1).ok_or(46)?;
    space
        .handle_fault(FIRST + PAGE_SIZE, raven_pager::FaultAccess::Read)
        .map_err(|_| 47)?;
    if translate(space, FIRST + PAGE_SIZE) != Some(source)
        || translate(space, SECOND).is_some()
        || object.page_state(1) != Some(raven_pager::PageState::Present)
    {
        return Err(48);
    }

    // This is the regression: the backing is resident but this private window has no PTE.
    space
        .handle_fault(SECOND, raven_pager::FaultAccess::Write)
        .map_err(|_| 49)?;
    let (installed, writable) = leaf(space, SECOND).ok_or(50)?;
    if installed != source || writable {
        return Err(51);
    }
    space
        .handle_fault(SECOND, raven_pager::FaultAccess::Write)
        .map_err(|_| 52)?;
    let (copy, writable) = leaf(space, SECOND).ok_or(53)?;
    if copy == source || !writable {
        return Err(54);
    }
    let source_ptr = crate::memory::frame::phys_to_virt(crate::memory::frame::PhysAddr(source));
    let copy_ptr = crate::memory::frame::phys_to_virt(crate::memory::frame::PhysAddr(copy));
    if source_ptr.is_null() || copy_ptr.is_null() {
        return Err(55);
    }
    // SAFETY: both pointers are live whole frames retained by `object` and `space`;
    // the COW leaf was proved distinct and writable above. Only its first byte changes.
    unsafe {
        if core::slice::from_raw_parts(copy_ptr, 32) != [0x5a; 32] {
            return Err(56);
        }
        copy_ptr.write(0xa5);
        if core::slice::from_raw_parts(source_ptr, 32) != [0x5a; 32] {
            return Err(57);
        }
    }
    // A repeated write fault must retain the private copy and its completed store.
    space
        .handle_fault(SECOND, raven_pager::FaultAccess::Write)
        .map_err(|_| 58)?;
    if leaf(space, SECOND) != Some((copy, true)) {
        return Err(59);
    }
    // SAFETY: the previous check proves `copy_ptr` still names the live private frame.
    if unsafe { copy_ptr.read() } != 0xa5 {
        return Err(60);
    }
    if !matches!(
        space.handle_fault(READ_ONLY, raven_pager::FaultAccess::Write),
        Err(FaultError::Errno(Errno::EFAULT))
    ) || translate(space, READ_ONLY).is_some()
    {
        return Err(61);
    }
    space
        .handle_fault(READ_ONLY, raven_pager::FaultAccess::Read)
        .map_err(|_| 62)?;
    if leaf(space, READ_ONLY) != Some((source, false)) {
        return Err(63);
    }
    space
        .handle_fault(SHARED, raven_pager::FaultAccess::Write)
        .map_err(|_| 64)?;
    if leaf(space, SHARED) != Some((source, true))
        || translate(space, FIRST + PAGE_SIZE) != Some(source)
        || object.frame_at(1) != Some(source)
    {
        return Err(65);
    }
    kprintln!("selftest: private-pager-window ok absent=installed cow=private");
    kprintln!("selftest: source=kept ro=denied read=source shared=source");
    kprintln!("selftest: stale=kept");
    // Two flushes may cover the first revocation. After the first one
    // succeeds, a new store and another sync must have a distinct id.
    let (_, _, old) = space.collect_pager_writeback(SHARED, PAGE_SIZE);
    if old.len() != 1 {
        return Err(66);
    }
    space.confirm_pager_revocations(&old);
    space
        .handle_fault(SHARED, raven_pager::FaultAccess::Write)
        .map_err(|_| 67)?;
    let (_, _, new) = space.collect_pager_writeback(SHARED, PAGE_SIZE);
    space.confirm_pager_revocations(&old);
    let (_, _, pending) = space.collect_pager_writeback(SHARED, PAGE_SIZE);
    if new.len() != 1 || new == old || pending != new {
        return Err(68);
    }
    space.confirm_pager_revocations(&new);
    space
        .handle_fault(SHARED, raven_pager::FaultAccess::Write)
        .map_err(|_| 91)?;
    // Drop the completion to exercise exactly the state left behind by a
    // missed shootdown acknowledgement, then identify it for a later sync.
    drop(
        space
            .protect(SHARED, PAGE_SIZE, prot::READ as u8)
            .map_err(|_| 92)?,
    );
    let (_, _, pending) = space.collect_pager_writeback(SHARED, PAGE_SIZE);
    if pending.len() != 1 || pending == new {
        return Err(93);
    }
    // This root was never active. Teardown must settle the outstanding
    // alias count before its last mapping can detach and trigger pageout.
    space.free_user_frames();
    let raven_pager::PageOut::Send(generation) = object.begin_page_out(1) else {
        return Err(69);
    };
    if !object.page_out_done(1, generation) || object.has_writable_pages() {
        return Err(70);
    }
    kprintln!("selftest: revocation delayed=ignored protect=retry");
    kprintln!("selftest: revocation teardown=settled");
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
    leaf(space, address).map(|(physical, _)| physical)
}

/// Frame and write bit of one leaf, used to distinguish COW from in-place widening.
fn leaf(space: &mut UserAddressSpace, address: u64) -> Option<(u64, bool)> {
    let virt = VirtAddr::new(address)?;
    let mut mapper = space.mapper().ok()?;
    mapper
        .translate(virt)
        .map(|(physical, flags, _)| (physical.0, flags.is_writable()))
}

fn fail(step: u8) -> ! {
    kprintln!("selftest: uspace failed step={step}");
    crate::boot::exit_qemu(0x11);
}
