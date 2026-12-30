// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `MEMOBJ_CREATE`, `MAP`, `UNMAP` and `PROTECT`.

use alloc::sync::Arc;
use alloc::vec::Vec;
use raven_kmem::Shared;

use core::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use raven_abi::errno::Errno;
#[cfg(target_arch = "aarch64")]
use raven_abi::layout::aarch64::{USER_END, USER_MIN};
#[cfg(target_arch = "x86_64")]
use raven_abi::layout::x86_64::{USER_END, USER_MIN};
use raven_abi::types::{Handle, Rights, map, memobj, prot};
use raven_usercopy::UserSlice;
use raven_vma::PAGE_SIZE;

use crate::driver::DmaBuffer;
use crate::memory::uspace::{InheritIdentity, MapInherit, PAGER_CLEAN_BATCH, trace_s930};
use crate::process::handle::MmioRegion;
use crate::process::status;
use crate::process::{self, Process, handle::MemObject, handle::Object};
use crate::syscall::SyscallFrame;
use crate::usercopy::copy_from_user;

/// Largest eager memory object accepted by `MEMOBJ_CREATE` (1 GiB).
const MAX_MEMOBJ_BYTES: u64 = 1 << 30;
/// Largest paged memory object: absolute file pages through the signed 64-bit range.
///
/// The pager page table is sparse (no per-page metadata before first touch), so a managed file
/// backing is bounded by the signed byte range, not the eager-object limit. The kernel still
/// charges real user VA and frames at `MAP` and fault time.
const MAX_PAGER_BYTES: u64 = i64::MAX as u64 + 1;
/// POSIX `MS_ASYNC`.
const MS_ASYNC: usize = 1;
/// POSIX `MS_INVALIDATE`.
const MS_INVALIDATE: usize = 2;
/// POSIX `MS_SYNC`.
const MS_SYNC: usize = 4;

/// VF-16 fixture replacement VA for the two one-shot failure boundaries.
const VF16_FAIL_VA: u64 = 0x6300_1000;

/// The preparation/install boundary a VF-16 fault injection selects.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FileReplaceFault {
    /// Fail before the old mapping is touched.
    Prepare,
    /// Fail after the old mapping was removed, so the restore path must run.
    Install,
}

/// Select the VF-16 one-shot replacement failure for the fixture VA.
///
/// The boot flag is off by default. When `s18-vf16-fail` is present, the first occupied
/// replacement at [`VF16_FAIL_VA`] fails at the preparation boundary and the second fails after
/// the destructive preparation; later replacements run normally. This is a controlled test hook,
/// not a product behaviour.
fn file_replace_fault(addr: u64) -> Option<FileReplaceFault> {
    if addr != VF16_FAIL_VA || !vf16_fail_armed() {
        return None;
    }
    static STEP: AtomicU64 = AtomicU64::new(0);
    match STEP.fetch_add(1, Ordering::AcqRel) {
        0 => Some(FileReplaceFault::Prepare),
        1 => Some(FileReplaceFault::Install),
        _ => None,
    }
}

fn vf16_fail_armed() -> bool {
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Acquire) {
        1 => false,
        2 => true,
        _ => {
            let armed = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s18-vf16-fail");
            STATE.store(if armed { 2 } else { 1 }, Ordering::Release);
            armed
        }
    }
}

enum MappedObject {
    Anonymous,
    Initfs,
    MemObject(Shared<MemObject>),
    Grant(Shared<crate::syscall::file_backing::FileMapGrant>),
    Mmio(Arc<MmioRegion>),
    BootBlob(Shared<MemObject>),
    Dma(Arc<DmaBuffer>),
}

/// Debug hook: a TLB shootdown must never run while this CPU holds an address-space mutex.
struct AddressSpaceLockProbe;

impl AddressSpaceLockProbe {
    fn held() -> Self {
        crate::sched::smp::percpu::note_unmap_lock_held(true);
        Self
    }
}

impl Drop for AddressSpaceLockProbe {
    fn drop(&mut self) {
        crate::sched::smp::percpu::note_unmap_lock_held(false);
    }
}

/// `pager_describe(object: Handle, record: *const PagerRelease, len: usize) -> 0` (raw 0x103).
///
/// The pager that created `object` attaches the exact provider lease the kernel must release at
/// the object's last client handle or mapping. The record is six little-endian `u64` fields:
/// `provider, ino, incarnation, backing, seq, token`. The selector is in the reserved `0x100..`
/// pager range, after `PAGER_SUPPLY=0x100`, `FILE_BACKING_CTL=0x101` and `VFS_PATH_CTL=0x102`;
/// it is not a `raven-abi` variant.
pub const PAGER_DESCRIBE: usize = 0x103;
/// Exact `pager_describe` record size.
pub const PAGER_DESCRIBE_LEN: usize = 48;

pub(crate) fn pager_describe(frame: &SyscallFrame) -> Result<usize, Errno> {
    let handle = Handle(u32::try_from(frame.rdi).map_err(|_| Errno::EBADF)?);
    let len = usize::try_from(frame.rdx).map_err(|_| Errno::EINVAL)?;
    if len != PAGER_DESCRIBE_LEN {
        return Err(Errno::EINVAL);
    }
    let mut record = [0u8; PAGER_DESCRIBE_LEN];
    copy_from_user(&mut record, UserSlice::new(frame.rsi, len as u64)?)?;
    let mut fields = [0u64; 6];
    for (field, chunk) in fields.iter_mut().zip(record.chunks_exact(8)) {
        *field = u64::from_le_bytes(chunk.try_into().map_err(|_| Errno::EINVAL)?);
    }
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let object = caller.handles.lock().get(handle, Rights::NONE)?.clone();
    let Object::Memory(memory) = object else {
        return Err(Errno::EBADF);
    };
    if !memory.is_pager(&caller) {
        return Err(Errno::EPERM);
    }
    memory.set_release(crate::process::handle::PagerRelease {
        provider: fields[0],
        ino: fields[1],
        incarnation: fields[2],
        backing: fields[3],
        seq: fields[4],
        token: fields[5],
    })?;
    Ok(0)
}

/// `memobj_create(len, flags) -> Handle`.
pub fn memobj_create(frame: &SyscallFrame) -> Result<usize, Errno> {
    let len = frame.rdi;
    let flags = usize::try_from(frame.rsi).map_err(|_| Errno::EINVAL)?;
    let paged = flags & memobj::PAGER != 0;
    let limit = if paged {
        MAX_PAGER_BYTES
    } else {
        MAX_MEMOBJ_BYTES
    };
    if flags & !memobj::PAGER != 0 || len == 0 || !len.is_multiple_of(PAGE_SIZE) || len > limit {
        return Err(Errno::EINVAL);
    }
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let trace = trace_s927();
    let heap_before = if trace {
        crate::memory::heap::stats().0
    } else {
        0
    };
    let object = if paged {
        MemObject::new_paged(len / PAGE_SIZE, &caller)?
    } else {
        MemObject::new(len / PAGE_SIZE)?
    };
    if trace {
        trace_s927_create(&object, paged, heap_before);
    }
    let rights = Rights::READ
        .union(Rights::WRITE)
        .union(Rights::MAP)
        .union(Rights::EXEC)
        .union(Rights::DUP)
        .union(Rights::TRANSFER);
    let raw = caller
        .handles
        .lock()
        .insert(Object::Memory(object.clone()), rights)?;
    if paged {
        object.set_pager_handle(raw.0);
    }
    Ok(raw.0 as usize)
}

/// `pager_supply(object, offset, data, data_len) -> 0` (contract C18).
pub fn pager_supply(frame: &SyscallFrame) -> Result<usize, Errno> {
    let process = process::current().ok_or(Errno::ESRCH)?;
    let handle = Handle(u32::try_from(frame.rdi).map_err(|_| Errno::EBADF)?);
    let offset = frame.rsi;
    let data_len = usize::try_from(frame.r10).map_err(|_| Errno::EINVAL)?;
    if data_len == 0 || data_len > PAGE_SIZE as usize || !offset.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    let object = {
        let handles = process.handles.lock();
        match handles.get(handle, Rights::WRITE) {
            Ok(Object::Memory(object)) => object.clone(),
            Ok(_) => return Err(Errno::EBADF),
            Err(Errno::EACCES) => return Err(Errno::EPERM),
            Err(error) => return Err(error),
        }
    };
    if !object.is_pager(&process) {
        return Err(Errno::EPERM);
    }
    let end = offset.checked_add(PAGE_SIZE).ok_or(Errno::EINVAL)?;
    if end > object.len() {
        return Err(Errno::EINVAL);
    }
    let mut fill = crate::process::handle::FillFrame::new()?;
    let source = UserSlice::new(frame.rdx, data_len as u64)?;
    copy_from_user(fill.prefix(data_len)?, source)?;
    object.supply_frame(offset / PAGE_SIZE, fill, None)?;
    if trace_s927() {
        crate::kprintln!(
            "s927: supply page={} pager-records={} pager-bytes={}",
            offset / PAGE_SIZE,
            object.pager_records(),
            object.pager_bytes()
        );
    }
    Ok(0)
}

/// `map(proc, memobj, offset, addr, len, flags) -> addr`.
pub fn map(frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let target = lookup_process(&caller, Handle(frame.rdi as u32), Rights::MAP)?;
    let raw_memobj = u32::try_from(frame.rsi).map_err(|_| Errno::EINVAL)?;
    let offset = frame.rdx;
    let addr = frame.r10;
    let len = frame.r8;
    let flags = usize::try_from(frame.r9).map_err(|_| Errno::EINVAL)?;

    let allowed = prot::MASK
        | ((map::FIXED
            | map::ELF_WINDOW
            | map::REPLACE
            | map::FILE_REPLACE
            | map::SHARED
            | map::NOFORK
            | map::ZERO_ON_FORK)
            << map::SHIFT);
    if flags & !allowed != 0 {
        return Err(Errno::EINVAL);
    }
    let protection = (flags & prot::MASK) as u8;
    if protection & !(prot::MASK as u8) != 0 {
        return Err(Errno::EINVAL);
    }
    if protection & (prot::WRITE as u8) != 0 && protection & (prot::EXEC as u8) != 0 {
        return Err(Errno::EINVAL);
    }
    let map_flags = flags >> map::SHIFT;
    let fixed = map_flags & map::FIXED != 0;
    let replace = map_flags & map::REPLACE != 0;
    let file_replace = map_flags & map::FILE_REPLACE != 0;
    let shared = map_flags & map::SHARED != 0;
    let nofork = map_flags & map::NOFORK != 0;
    let zero_on_fork = map_flags & map::ZERO_ON_FORK != 0;
    if replace && !fixed {
        return Err(Errno::EINVAL);
    }
    // VF-16: an atomic file replacement is one destructive commit. It cannot be combined with
    // the reservation-only REPLACE, and this cut admits only a private file-view replacement.
    if file_replace && (!fixed || replace || shared) {
        return Err(Errno::EINVAL);
    }
    if nofork && zero_on_fork {
        return Err(Errno::EINVAL);
    }
    if zero_on_fork && shared {
        return Err(Errno::EINVAL);
    }
    if len == 0 || !len.is_multiple_of(PAGE_SIZE) || !addr.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }

    // Provider IPC and any necessary boundary read precede VM locks. A
    // nonfixed first page holds a text lease but is only mapped readable.
    let mut authority = None;
    let (object, max_prot, offset) = if map_flags & map::ELF_WINDOW != 0 {
        if frame.rdi != u64::from(Handle::SELF_PROC.0)
            || protection == 0
            || (!fixed && (protection != prot::READ as u8 || addr != 0))
        {
            return Err(Errno::EINVAL);
        }
        let (start, prefix) = map::elf_window(map_flags, offset, len).ok_or(Errno::EINVAL)?;
        let source = super::exec::exec_file(&caller, frame.rsi)?;
        let request = if fixed {
            protection
        } else {
            (prot::READ | prot::EXEC) as u8
        };
        let (held, tail) =
            process::exec::FileAuthority::library(&caller, &source, start, len, request, prefix)?;
        let (object, offset) = match tail {
            Some(page) => (MappedObject::MemObject(page), 0),
            None => (MappedObject::Grant(held.grant.clone()), start),
        };
        authority = Some(held);
        (object, protection, offset)
    } else {
        let (object, ceiling) =
            resolve_object(&caller, raw_memobj, offset, len, protection, shared)?;
        (object, ceiling, offset)
    };
    let inherit = if nofork {
        MapInherit::NoFork
    } else if zero_on_fork {
        MapInherit::ZeroOnFork
    } else {
        MapInherit::Inherit
    };
    let identity = InheritIdentity {
        handle: raw_memobj,
        object: match &object {
            MappedObject::MemObject(object) | MappedObject::BootBlob(object) => Some(object.id()),
            _ => None,
        },
    };

    if file_replace
        && (!Arc::ptr_eq(&caller, &target)
            || !match &object {
                MappedObject::MemObject(object) => object.is_paged(),
                MappedObject::Grant(_) => true,
                _ => false,
            })
    {
        // Only the caller's own paged file grant can be replaced atomically in this cut. An
        // arbitrary memobj, a boot blob, a device or another process's address space is not a
        // file view and has no rollback path here.
        return Err(Errno::EINVAL);
    }

    if fixed {
        let end = addr.checked_add(len).ok_or(Errno::EINVAL)?;
        if addr < USER_MIN || end > USER_END {
            return Err(Errno::EINVAL);
        }
    }

    // Read the target's soft address-space limit before taking the address-space lock; the
    // limit is only consumed here and never needs to be held with the mapping tree.
    let address_space_limit = target
        .limits
        .lock()
        .get(status::RLIMIT_AS)
        .map_or(status::RLIM_INFINITY, |limit| limit.cur);

    // Mapping replacement and new shared aliases must serialize with backing revocation and
    // shrink so a writer cannot check pins and then miss an alias installed under this lock.
    let _lifecycle = crate::memory::uspace::backing_lifecycle();
    let mut guard = target.address_space.lock();
    let probe = AddressSpaceLockProbe::held();
    let address_space = guard.as_mut().ok_or(Errno::ESRCH)?;
    let mapped = address_space
        .vmas()
        .iter()
        .fold(0u64, |total, vma| total.saturating_add(vma.len()));
    if replace {
        // A replacement releases the reservation it overwrites, so admission is against the
        // net footprint. Both checks stay before the commit below.
        replacement_admission(
            address_space.is_reservation(addr, len),
            address_space_limit,
            mapped,
            len,
        )?;
    } else if file_replace {
        // A free range is an ordinary fixed map; an occupied one releases its old file range
        // in the same commit. Admit the net footprint for each shape.
        let existing = if address_space.vmas().is_free(addr, len) {
            0
        } else {
            len
        };
        if !status::address_space_admits(address_space_limit, mapped.saturating_sub(existing), len)
        {
            return Err(Errno::ENOMEM);
        }
    } else if !status::address_space_admits(address_space_limit, mapped, len) {
        return Err(Errno::ENOMEM);
    }
    target.authorize_map(
        protection,
        shared,
        replace || file_replace,
        !Arc::ptr_eq(&caller, &target),
    )?;
    let publication = authority
        .as_ref()
        .map(|_| process::exec::EXEC_AUTHORITY.lock());
    if let Some(held) = &authority {
        held.validate_authority()?;
    }
    let mut deferred = Vec::new();
    let mut saved_file = Vec::new();
    let mut injected_install = false;
    let vaddr = if file_replace {
        if address_space.vmas().is_free(addr, len) {
            // Nothing to replace; the common map below installs the first file view.
            addr
        } else {
            match file_replace_fault(addr) {
                Some(FileReplaceFault::Prepare) => return Err(Errno::ENOMEM),
                Some(FileReplaceFault::Install) => injected_install = true,
                None => {}
            }
            // Snapshot and unmap the old paged file segments under this lock; the new mapping
            // is installed below in the same lock hold, so no competing mapping can take the
            // range.
            let (saved, work) = address_space.begin_file_replace(addr, len)?;
            saved_file = saved;
            deferred = work;
            addr
        }
    } else if replace {
        // CR-24 validated the target as an anonymous PROT_NONE reservation above; the unmap
        // and the map below are the one commit while the address-space lock is held.
        deferred.push(address_space.unmap(addr, len)?);
        addr
    } else if fixed {
        if !address_space.vmas().is_free(addr, len) {
            return Err(Errno::EEXIST);
        }
        addr
    } else {
        let hint = if addr == 0 {
            address_space.mmap_base()
        } else {
            addr
        };
        address_space
            .vmas()
            .find_free(len, hint, PAGE_SIZE)
            .ok_or(Errno::ENOMEM)?
    };

    let mapped_object = match &object {
        MappedObject::MemObject(object) | MappedObject::BootBlob(object) => Some(object.id()),
        MappedObject::Grant(grant) => Some(grant.backing.object().id()),
        _ => None,
    };
    let mapped = if injected_install {
        Err(Errno::ENOMEM)
    } else {
        match object {
            MappedObject::Anonymous => address_space.map_anonymous(vaddr, len, protection),
            MappedObject::Initfs => {
                address_space.map_initfs(vaddr, len, offset, protection, max_prot)
            }
            MappedObject::MemObject(object) => {
                let hold = authority
                    .as_ref()
                    .filter(|_| protection & prot::EXEC as u8 != 0)
                    .map(|held| held.grant.clone());
                address_space.map_memobj_with_hold(
                    vaddr, len, offset, protection, max_prot, object, shared, None, hold,
                )
            }
            MappedObject::Grant(grant) => address_space.map_memobj(
                vaddr,
                len,
                offset,
                protection,
                max_prot,
                grant.backing.object().clone(),
                shared,
                Some(grant),
            ),
            MappedObject::Mmio(region) => match region.phys().checked_add(offset) {
                Some(physical) => {
                    let writable = protection & (prot::WRITE as u8) != 0;
                    address_space.map_mmio(vaddr, len, physical, writable)
                }
                None => Err(Errno::EINVAL),
            },
            MappedObject::BootBlob(object) => address_space.map_memobj(
                vaddr, len, offset, protection, max_prot, object, false, None,
            ),
            MappedObject::Dma(buffer) => {
                let non_cacheable = buffer.flags() & crate::driver::DMA_FLAG_NON_CACHEABLE != 0;
                let writable = protection & (prot::WRITE as u8) != 0;
                address_space.map_dma(vaddr, len, offset, writable, non_cacheable, buffer)
            }
        }
    };
    drop(publication);
    if let Err(error) = mapped {
        if file_replace {
            // The new install failed and rolled its own partial VMA back; put the old file
            // segments and their private copy-on-write leaves back before the lock is released.
            address_space.restore_file_mappings(&saved_file);
        } else if replace {
            // The old reservation was removed under the lock; put an equivalent PROT_NONE
            // reservation back so a failed replace does not leave a hole.
            if address_space.map_anonymous(addr, len, 0).is_ok() {
                address_space.set_inherit(
                    addr,
                    len,
                    MapInherit::Inherit,
                    InheritIdentity::default(),
                );
            }
        }
        drop(guard);
        drop(probe);
        if file_replace {
            // The restored leaves own the frames in these completions; flush the range but do
            // not recycle them.
            for work in deferred {
                let _ = work.flush_without_release();
            }
        } else {
            for work in deferred {
                let _ = work.finish();
            }
        }
        return Err(error);
    }
    if mapped.is_ok() {
        if file_replace && let Some(end) = vaddr.checked_add(len) {
            crate::memory::uspace::remove_mem_alias_range(target.id, vaddr, end);
        }
        if let Some(id) = mapped_object {
            crate::memory::uspace::note_mem_alias(target.id, id, vaddr, len);
        }
    }
    address_space.set_inherit(vaddr, len, inherit, identity);
    drop(guard);
    drop(probe);
    for work in deferred {
        let _ = work.finish();
    }
    Ok(vaddr as usize)
}

/// Write back one collected target list in bounded batches.
///
/// FreeBSD `vm_object_page_clean_flush` flushes a resident-page cluster as one unit bounded by
/// `BLIST_MAX_ALLOC`; Raven's pager wire contract carries one page per `PageOut` packet, so a
/// batch is a bounded run of page calls and the backend sees one call per page in that run.
fn writeback_batches(
    caller: &Arc<Process>,
    dirty: &[(Shared<MemObject>, u64)],
    label: &str,
) -> Result<(), Errno> {
    let batches = dirty.len().div_ceil(PAGER_CLEAN_BATCH);
    for batch in dirty.chunks(PAGER_CLEAN_BATCH) {
        for (object, page) in batch {
            crate::memory::pager::page_out(caller, object, *page)?;
        }
    }
    if trace_s930() {
        crate::kprintln!("s930: {} dirty={} batches={}", label, dirty.len(), batches);
    }
    Ok(())
}

/// `unmap(proc, addr, len) -> 0`.
pub fn unmap(frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let target = lookup_process(&caller, Handle(frame.rdi as u32), Rights::MAP)?;
    let addr = frame.rsi;
    let len = frame.rdx;
    validate_range(addr, len)?;
    let lifecycle = crate::memory::uspace::backing_lifecycle();
    let (dirty, flush, covered, shared_range, deferred, root, end, _root_lease) = {
        let mut guard = target.address_space.lock();
        let _probe = AddressSpaceLockProbe::held();
        let address_space = guard.as_mut().ok_or(Errno::ESRCH)?;
        let end = addr.checked_add(len).ok_or(Errno::EINVAL)?;
        target.authorize_image_write(addr, end, 0, !Arc::ptr_eq(&caller, &target))?;
        let shared_range = address_space.shared_futex_range(addr, len);
        let root = address_space.root().0;
        let root_incarnation = address_space.root_incarnation();
        // Retain this root incarnation through the alias flushes below, including after the
        // deferred unmap drops its own completion lease.
        let root_lease = crate::memory::root_lifecycle::ROOT_LIFECYCLE
            .lease_root(root, root_incarnation)
            .ok_or(Errno::ENOMEM)?;
        // Collect before the mapping disappears; the object Arcs keep the pages alive for the
        // PageOut requests below. Collection also revokes write access on every alias.
        let (dirty, flush, covered) = address_space.collect_pager_writeback(addr, len);
        let deferred = address_space.unmap(addr, len)?;
        // A later map can reuse this address as soon as the guard is released.
        crate::memory::uspace::remove_mem_alias_range(target.id, addr, end);
        (
            dirty,
            flush,
            covered,
            shared_range,
            deferred,
            root,
            end,
            root_lease,
        )
    };
    if addr.checked_add(PAGE_SIZE) == Some(VF16_FAIL_VA) && vf16_fail_armed() {
        crate::memory::uspace::check_file_unmap_aliases(target.id, addr, end);
    }
    // The address-space lock is released above. Wait for the remote TLB acknowledgement and
    // recycle frames only now, so an aarch64 peer blocked on this mutex can take the TLB SGI.
    // An unconfirmed revocation quarantines the frames instead of recycling them.
    let (completed, mappings) = deferred.finish_holding_mappings();
    if !completed {
        crate::kprintln!(
            "unmap: revocation unconfirmed pid={} quarantined={} ranges={}",
            target.id,
            crate::memory::uspace::quarantined_frames(),
            crate::memory::uspace::quarantined_ranges()
        );
    }
    // Aliases inside the removed range are confirmed by this unmap's own flush. An alias outside
    // it shares the frame and was revoked too; that alias needs the extra range flush below.
    if completed && !covered.is_empty() {
        let mut guard = target.address_space.lock();
        if let Some(address_space) = guard.as_mut() {
            let inside: Vec<(u64, u64)> = covered
                .iter()
                .copied()
                .filter(|(_, address)| *address >= addr && *address < end)
                .collect();
            address_space.confirm_pager_revocations(&inside);
        }
    }
    let mut alias_completed = true;
    if let Some((start, flush_end)) = flush {
        // Alias pages outside the unmapped range were revoked too; the deferred flush only
        // covered this range.
        if start < addr || flush_end > end {
            alias_completed = crate::sched::smp::shootdown::flush_range_for_root(
                root,
                start,
                flush_end.saturating_sub(start),
            );
            if alias_completed && !covered.is_empty() {
                let mut guard = target.address_space.lock();
                if let Some(address_space) = guard.as_mut() {
                    address_space.confirm_pager_revocations(&covered);
                }
            }
        }
    }
    drop(lifecycle);
    crate::syscall::futex::remove_private_range(target.id, addr, addr.saturating_add(len));
    if let Some((object, start, end)) = shared_range {
        crate::syscall::futex::remove_shared_range(target.id, object, start, end);
    }
    // Keep the backing and writer grant live until every PageOut is terminal.
    // A client count on the page object alone cannot exclude a new text grant.
    let writeback = writeback_batches(&caller, &dirty, "unmap");
    for mapping in mappings {
        let origin = mapping.grant.as_ref().and_then(|grant| grant.origin());
        drop(mapping);
        if let Some(file) = origin {
            crate::ipc::router::close_file(file);
        }
    }
    writeback?;
    // The mapping is gone, but an unconfirmed revocation must not be reported as success.
    crate::memory::protect_complete::unmap_result(completed)?;
    if !alias_completed {
        return Err(Errno::EAGAIN);
    }
    Ok(0)
}

/// `msync(proc, addr, len, flags) -> 0`.
///
/// Only shared pager-backed mappings have pages to write back. Both accepted flags use the same
/// state machine and join an in-flight writeback: `MS_SYNC` returns only after every in-scope page
/// has a terminal result. This implementation also completes `MS_ASYNC` writeback before returning
/// (there is no background pageout thread yet), so the caller observes the same error contract.
/// `MS_INVALIDATE` has no additional effect because private copies are never cached across
/// page-outs.
pub fn msync(frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let target = lookup_process(&caller, Handle(frame.rdi as u32), Rights::MAP)?;
    let addr = frame.rsi;
    let len = frame.rdx;
    let flags = usize::try_from(frame.r10).map_err(|_| Errno::EINVAL)?;
    if flags & !(MS_ASYNC | MS_INVALIDATE | MS_SYNC) != 0 || flags & (MS_ASYNC | MS_SYNC) == 0 {
        return Err(Errno::EINVAL);
    }
    validate_range(addr, len)?;
    let lifecycle = crate::memory::uspace::backing_lifecycle();
    let (dirty, flush, covered, root, _root_lease) = {
        let mut guard = target.address_space.lock();
        let address_space = guard.as_mut().ok_or(Errno::ESRCH)?;
        let root = address_space.root().0;
        let root_incarnation = address_space.root_incarnation();
        let root_lease = crate::memory::root_lifecycle::ROOT_LIFECYCLE
            .lease_root(root, root_incarnation)
            .ok_or(Errno::ENOMEM)?;
        let (dirty, flush, covered) = address_space.collect_pager_writeback(addr, len);
        (dirty, flush, covered, root, root_lease)
    };
    // C18: the address-space lock is released before the pager IPC wait. The write-protect is
    // published to every CPU that can hold the root before the pager reads the frame. An
    // unconfirmed revocation is not a successful synchronous writeback: the page stays dirty and
    // the alias stays counted until a later flush is acknowledged.
    if let Some((start, end)) = flush
        && !crate::sched::smp::shootdown::flush_range_for_root(
            root,
            start,
            end.saturating_sub(start),
        )
    {
        return Err(Errno::EAGAIN);
    }
    if !covered.is_empty() {
        let mut guard = target.address_space.lock();
        if let Some(address_space) = guard.as_mut() {
            address_space.confirm_pager_revocations(&covered);
        }
    }
    drop(lifecycle);
    let label = if flags & MS_SYNC != 0 {
        "msync-sync"
    } else {
        "msync-async"
    };
    writeback_batches(&caller, &dirty, label)?;
    Ok(0)
}

/// Unmap `[addr, addr + len)` from the calling process for `THREAD_EXIT_EX`.
///
/// The exiting thread is already on its kernel stack, so removing its user
/// stack is safe; an invalid or already-unmapped range is ignored (the caller
/// never returns to user mode).
pub fn unmap_current(addr: u64, len: u64) {
    let Some(caller) = process::current() else {
        return;
    };
    if validate_range(addr, len).is_err() {
        return;
    }
    let Some(end) = addr.checked_add(len) else {
        return;
    };
    let _lifecycle = crate::memory::uspace::backing_lifecycle();
    let deferred = {
        let mut guard = caller.address_space.lock();
        let _probe = AddressSpaceLockProbe::held();
        let Some(address_space) = guard.as_mut() else {
            return;
        };
        let Ok(deferred) = address_space.unmap(addr, len) else {
            return;
        };
        crate::memory::uspace::remove_mem_alias_range(caller.id, addr, end);
        deferred
    };
    deferred.finish();
}

/// `protect(proc, addr, len, prot) -> 0`.
pub fn protect(frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let target = lookup_process(&caller, Handle(frame.rdi as u32), Rights::MAP)?;
    let addr = frame.rsi;
    let len = frame.rdx;
    let protection = u8::try_from(frame.r10).map_err(|_| Errno::EINVAL)?;
    validate_range(addr, len)?;
    if protection & !(prot::MASK as u8) != 0
        || (protection & (prot::WRITE as u8) != 0 && protection & (prot::EXEC as u8) != 0)
    {
        return Err(Errno::EINVAL);
    }
    let _lifecycle = crate::memory::uspace::backing_lifecycle();
    let deferred = {
        let mut guard = target.address_space.lock();
        let _probe = AddressSpaceLockProbe::held();
        let address_space = guard.as_mut().ok_or(Errno::ESRCH)?;
        let end = addr.checked_add(len).ok_or(Errno::EINVAL)?;
        target.authorize_image_write(addr, end, protection, !Arc::ptr_eq(&caller, &target))?;
        address_space.protect(addr, len, protection)?
    };
    deferred.finish()?;
    Ok(0)
}

fn lookup_process(
    caller: &Arc<Process>,
    handle: Handle,
    rights: Rights,
) -> Result<Arc<Process>, Errno> {
    let handles = caller.handles.lock();
    match handles.get(handle, rights)? {
        Object::Process(process) => Ok(Arc::clone(process)),
        _ => Err(Errno::EBADF),
    }
}

fn resolve_object(
    caller: &Arc<Process>,
    raw: u32,
    offset: u64,
    len: u64,
    protection: u8,
    shared: bool,
) -> Result<(MappedObject, u8), Errno> {
    if raw == Handle::NONE.0 {
        if shared || offset != 0 {
            return Err(Errno::EINVAL);
        }
        return Ok((MappedObject::Anonymous, prot::MASK as u8));
    }
    if !offset.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    let handle = Handle(raw);
    let exec = protection & (prot::EXEC as u8) != 0;
    if raw == Handle::INITFS.0 {
        if shared {
            return Err(Errno::EINVAL);
        }
        let mut needed = Rights::READ.union(Rights::MAP);
        if exec {
            needed = needed.union(Rights::EXEC);
        }
        let handles = caller.handles.lock();
        match handles.get(Handle::INITFS, needed)? {
            Object::MemObjectInitfs => {
                let exec_authorized = handles
                    .rights(Handle::INITFS)
                    .is_ok_and(|rights| rights.contains(Rights::EXEC));
                Ok((
                    MappedObject::Initfs,
                    mapping_ceiling(protection, false, exec_authorized),
                ))
            }
            _ => Err(Errno::EBADF),
        }
    } else {
        enum Kind {
            Initfs,
            Memory,
            Grant,
            Mmio,
            Blob,
            Dma,
        }
        let kind = {
            let handles = caller.handles.lock();
            match handles.get(handle, Rights::NONE) {
                Ok(Object::MemObjectInitfs) => Kind::Initfs,
                Ok(Object::Memory(_)) => Kind::Memory,
                Ok(Object::FileMapGrant(_)) => Kind::Grant,
                Ok(Object::MmioRegion(_)) => Kind::Mmio,
                Ok(Object::BootBlob(_)) => Kind::Blob,
                Ok(Object::DmaBuffer(_)) => Kind::Dma,
                Ok(_) => return Err(Errno::EBADF),
                Err(error) => return Err(error),
            }
        };
        match kind {
            Kind::Grant => {
                let (grant, ceiling) = crate::syscall::file_backing::resolve_grant(
                    caller, handle, offset, len, shared, protection,
                )?;
                Ok((MappedObject::Grant(grant), ceiling))
            }
            Kind::Initfs => {
                // A transferred initfs handle keeps the strict well-known-handle rules: the
                // backing stays `Backing::Initfs`, so `protect` cannot make the physical pages
                // writable, and shared mappings are not allowed.
                if shared {
                    return Err(Errno::EINVAL);
                }
                let mut needed = Rights::READ.union(Rights::MAP);
                if exec {
                    needed = needed.union(Rights::EXEC);
                }
                let handles = caller.handles.lock();
                match handles.get(handle, needed)? {
                    Object::MemObjectInitfs => {
                        let exec_authorized = handles
                            .rights(handle)
                            .is_ok_and(|rights| rights.contains(Rights::EXEC));
                        Ok((
                            MappedObject::Initfs,
                            mapping_ceiling(protection, false, exec_authorized),
                        ))
                    }
                    _ => Err(Errno::EBADF),
                }
            }
            Kind::Memory => {
                let needed = memory_mapping_rights(protection, shared);
                let handles = caller.handles.lock();
                match handles.get(handle, needed)? {
                    Object::Memory(object) => {
                        let exec_authorized = handles
                            .rights(handle)
                            .is_ok_and(|rights| rights.contains(Rights::EXEC));
                        let write_authorized = handles
                            .rights(handle)
                            .is_ok_and(|rights| rights.contains(Rights::WRITE));
                        Ok((
                            MappedObject::MemObject(object.clone()),
                            mapping_ceiling(
                                protection,
                                write_authorized || (!shared && object.is_paged()),
                                exec_authorized,
                            ),
                        ))
                    }
                    _ => Err(Errno::EBADF),
                }
            }
            Kind::Mmio => {
                if exec {
                    return Err(Errno::EINVAL);
                }
                let mut needed = Rights::MAP;
                if protection & (prot::WRITE as u8) != 0 {
                    needed = needed.union(Rights::WRITE);
                }
                let region = {
                    let handles = caller.handles.lock();
                    match handles.get(handle, needed) {
                        Ok(Object::MmioRegion(region)) => Arc::clone(region),
                        Ok(_) => return Err(Errno::EPERM),
                        Err(Errno::EACCES) => return Err(Errno::EPERM),
                        Err(error) => return Err(error),
                    }
                };
                let end = offset.checked_add(len).ok_or(Errno::EINVAL)?;
                if end > region.len() {
                    return Err(Errno::EINVAL);
                }
                Ok((MappedObject::Mmio(region), protection))
            }
            Kind::Blob => {
                if protection & (prot::WRITE as u8) != 0 {
                    return Err(Errno::EPERM);
                }
                if shared {
                    return Err(Errno::EINVAL);
                }
                let handles = caller.handles.lock();
                match handles.get(handle, Rights::MAP)? {
                    Object::BootBlob(object) => {
                        Ok((MappedObject::BootBlob(object.clone()), protection))
                    }
                    _ => Err(Errno::EBADF),
                }
            }
            Kind::Dma => {
                let mut needed = Rights::MAP;
                if protection & (prot::WRITE as u8) != 0 {
                    needed = needed.union(Rights::WRITE);
                }
                let buffer = {
                    let handles = caller.handles.lock();
                    match handles.get(handle, needed) {
                        Ok(Object::DmaBuffer(buffer)) => Arc::clone(buffer),
                        Ok(_) => return Err(Errno::EPERM),
                        Err(Errno::EACCES) => return Err(Errno::EPERM),
                        Err(error) => return Err(error),
                    }
                };
                let end = offset.checked_add(len).ok_or(Errno::EINVAL)?;
                if end > buffer.len() {
                    return Err(Errno::EINVAL);
                }
                Ok((MappedObject::Dma(buffer), protection))
            }
        }
    }
}

/// Rights a file-backed memory object must carry for one mapping request.
///
/// FreeBSD `sys/kern/vfs_vnops.c::vn_mmap` takes a shared mapping's write permission from the
/// backing open (`FWRITE`); a private writable view is copy-on-write and must not require
/// `WRITE` on the object. `EXEC` remains a capability of the mapped object.
fn memory_mapping_rights(protection: u8, shared: bool) -> Rights {
    let mut needed = Rights::MAP;
    if shared && protection & (prot::WRITE as u8) != 0 {
        needed = needed.union(Rights::WRITE);
    }
    if protection & (prot::EXEC as u8) != 0 {
        needed = needed.union(Rights::EXEC);
    }
    needed
}

/// Maximum protection a new capability-backed mapping may later hold.
///
/// FreeBSD `sys/kern/vfs_vnops.c::vn_mmap` builds `maxprot` from the backing open: a shared
/// mapping may later gain `WRITE` only when the open is writable, while a private paged mapping
/// can gain private COW write access. A read-only mapping of an ordinary delegated memory
/// object needs `Rights::WRITE` to gain write access. An explicitly writable private mapping
/// keeps its creation protection. Only `Rights::EXEC` on the mapped object grants `EXEC`. A
/// writable mapping is not an execution grant: a process with `MAP|WRITE` must not be able to
/// write code into an object it was not given execution authority over and then protect it
/// executable. Anonymous mappings keep the full ceiling and are the explicit JIT case (they
/// pass no object capability); `memobj_create` gives the creator the `EXEC` right, so a loader
/// that creates its own image object can map it executable or narrow the writable text it wrote
/// to RX. A delegated handle without `EXEC` cannot.
fn mapping_ceiling(protection: u8, max_write: bool, max_exec: bool) -> u8 {
    let mut max = protection;
    if max_write {
        max |= prot::WRITE as u8;
    }
    if max_exec {
        max |= prot::EXEC as u8;
    }
    max
}

/// True when the S927 constructor-footprint diagnostics are enabled (`s927-pagercheck`).
fn trace_s927() -> bool {
    crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s927-pagercheck")
}

/// Print the constructor footprint of a freshly created memory object.
///
/// S927 evidence: an ordinary object must carry no pager record, and a lazy pager object must not
/// build a resident record or a frame slot for every page before first touch.
fn trace_s927_create(object: &MemObject, paged: bool, heap_before: usize) {
    let heap_after = crate::memory::heap::stats().0;
    crate::kprintln!(
        "s927: create paged={} pages={}",
        paged as u8,
        object.len() / PAGE_SIZE,
    );
    crate::kprintln!(
        "s927: pager-records={} pager-bytes={}",
        object.pager_records(),
        object.pager_bytes(),
    );
    crate::kprintln!(
        "s927: frame-slots={} frame-slot-bytes={}",
        object.frame_slots(),
        object.frame_slot_bytes(),
    );
    crate::kprintln!(
        "s927: heap-allocated-bytes={}",
        heap_after.saturating_sub(heap_before)
    );
}

/// Validate a fixed replacement before the address space is changed.
///
/// `REPLACE` may only overwrite an anonymous `PROT_NONE` reservation (CR-24). Admission is
/// computed against the footprint after the replaced range is released, so a same-size
/// replacement does not count the old and new range together. A target that is not a
/// reservation is refused with `EEXIST` before any VMA or page-table change.
fn replacement_admission(
    is_reservation: bool,
    limit: u64,
    mapped: u64,
    len: u64,
) -> Result<(), Errno> {
    if !is_reservation {
        return Err(Errno::EEXIST);
    }
    if !status::address_space_admits(limit, mapped.saturating_sub(len), len) {
        return Err(Errno::ENOMEM);
    }
    Ok(())
}

fn validate_range(addr: u64, len: u64) -> Result<(), Errno> {
    if len == 0 || !len.is_multiple_of(PAGE_SIZE) || !addr.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    let end = addr.checked_add(len).ok_or(Errno::EINVAL)?;
    if addr < USER_MIN || end > USER_END {
        return Err(Errno::EINVAL);
    }
    Ok(())
}

#[cfg(test)]
#[path = "memory_ctl_ut.rs"]
mod tests;
