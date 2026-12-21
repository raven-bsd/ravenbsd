// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pager fault service: the address-space lock has been released by `process::handle_page_fault`.
//!
//! The first fault on an absent page owns one PageIn request; later faults wait on the object's
//! page queue. The supplied page is mapped after the wait. PageOut is the symmetric writeback used
//! by unmap; the pager reads the object frame itself (it holds the object handle).
//!
//! Both architectures share this state machine; the fault entry keeps each architecture's
//! exception and lock rules.

use core::sync::atomic::Ordering;

use alloc::sync::Arc;

use raven_abi::errno::Errno;
use raven_abi::signal::{FAULT_PAGE_BUS_ADDR, FAULT_PAGE_BUS_OBJ};
use raven_pager::{PAGE_IN, PageIn, PageOut};
use raven_usercopy::UserSlice;

use crate::kprintln;

use crate::memory::uspace::PagerFault;
use crate::process::Process;
use crate::process::handle::MemObject;

#[path = "pager_wait.rs"]
mod pager_wait;
use pager_wait::{JoinedResult, joined_result};

/// Resolve a pager fault or report why the caller could not retry it.
pub fn service(process: &Arc<Process>, fault: PagerFault) -> Result<(), Errno> {
    let object_id = if crate::syscall::dtrace::capture::enabled() {
        fault.object.upgrade().map_or(0, |object| object.id())
    } else {
        0
    };
    let scope = crate::syscall::dtrace::context::PagerScope::begin(1, object_id);
    let result = service_traced(process, fault, &scope);
    scope.finish(if result.is_ok() { 1 } else { 5 }, 0);
    result
}

fn service_traced(
    process: &Arc<Process>,
    fault: PagerFault,
    scope: &crate::syscall::dtrace::context::PagerScope,
) -> Result<(), Errno> {
    let PagerFault {
        object: object_ref,
        page,
        cr2,
        write,
        space,
        mapping,
        access,
        forward,
    } = fault;
    let Some(object) = object_ref.upgrade() else {
        return Err(Errno::EFAULT);
    };
    let object_id = object.id();
    let managed = object.managed();
    let size = object.content_size();
    let file_pages = size.div_ceil(crate::memory::frame::PAGE_SIZE);
    if managed.is_some() && page >= file_pages {
        note_fault_kind(FAULT_PAGE_BUS_ADDR);
        return Err(Errno::EFAULT);
    }
    let limit = if forward > 1
        && managed
            .as_ref()
            .is_some_and(|identity| identity.forward_fill)
        && crate::memory::frame::can_read_ahead()
    {
        file_pages.saturating_sub(page).min(u64::from(forward)) as u8
    } else {
        1
    };
    let (action, generation, pages) = object.begin_page_in_run(page, limit);
    match action {
        PageIn::Present => {
            scope.branch(1);
            // The page became present before this caller owned a PageIn: the fault needed no
            // object I/O, so it is a minor fault (NetBSD `uvm_fault_lower` present-page path).
            process.usage.minflt.fetch_add(1, Ordering::AcqRel);
            map(
                process, cr2, write, object_id, page, space, mapping, access, 0,
            )
            .then_some(())
            .ok_or(Errno::EFAULT)
        }
        // Every remaining outcome attempts or waits on pager I/O; NetBSD `uvm_fault_lower_io`
        // increments `ru_majflt` at that point, before the object get.
        PageIn::Failed => {
            scope.branch(4);
            process.usage.majflt.fetch_add(1, Ordering::AcqRel);
            note_fault_kind(FAULT_PAGE_BUS_OBJ);
            Err(Errno::EFAULT)
        }
        PageIn::Wait => {
            scope.branch(2);
            process.usage.majflt.fetch_add(1, Ordering::AcqRel);
            // A failed page is terminal: the wait predicate only accepts an in-flight PageIn,
            // so a fault that arrives after the failure wake returns EIO instead of enqueuing.
            let saved = crate::syscall::dtrace::context::wait_for(scope.tag(), 2);
            let waited = object.wait_page_in(page);
            crate::syscall::dtrace::context::wait_restore(saved);
            let mapped = waited.is_ok() && {
                if cr2 == VF13_FAULT_VA
                    && access == raven_pager::FaultAccess::Read
                    && crate::memory::paging::cmdline()
                        .split_ascii_whitespace()
                        .any(|token| token == "s17-vf13-token")
                {
                    vf13_wait();
                }
                map(
                    process, cr2, write, object_id, page, space, mapping, access, 0,
                )
            };
            match joined_result(
                waited.is_ok(),
                mapped,
                object.page_state(page) == Some(raven_pager::PageState::Absent),
            ) {
                JoinedResult::Resolved => Ok(()),
                // A successful PageIn followed by a denied/replaced mapping is
                // still a VM fault, not a provider I/O error (NetBSD relock).
                JoinedResult::MappingFailure => Err(Errno::EFAULT),
                JoinedResult::Retry => {
                    // This attempt did not install a page; retry is not map completion.
                    scope.finish(5, 0);
                    // A client retired its PageIn; the surviving joiner owns the retry.
                    Ok(())
                }
                JoinedResult::ProviderFailure => {
                    note_fault_kind(FAULT_PAGE_BUS_OBJ);
                    Err(Errno::EFAULT)
                }
            }
        }
        PageIn::Send => {
            scope.branch(3);
            process.usage.majflt.fetch_add(1, Ordering::AcqRel);
            // Do not keep a strong object reference on the faulting thread's kernel stack
            // across the provider wait: a client retired in that wait must not leak the object.
            let Some(server) = object.pager_process() else {
                object.fail_page(page, generation);
                object.abandon_optional_fills(page, generation, pages);
                note_fault_kind(FAULT_PAGE_BUS_OBJ);
                return Err(Errno::EFAULT);
            };
            let admitted_seq = managed.as_ref().map(|m| m.seq);
            let result = if let Some(managed) = managed {
                let packet = if pages > 1 {
                    raven_pager::managed::ManagedPacket::page_in_run(
                        managed.key,
                        managed.backing,
                        managed.seq,
                        page,
                        managed.lease,
                        pages,
                    )
                } else {
                    raven_pager::managed::ManagedPacket::page_in(
                        managed.key,
                        managed.backing,
                        managed.seq,
                        page,
                        managed.lease,
                    )
                };
                crate::ipc::router::managed_call_key(
                    process, server, packet, object, generation, size,
                )
            } else {
                let key = object.pager_handle();
                drop(object);
                crate::ipc::router::pager_call_key(process, server, key, page, PAGE_IN)
            };
            let Some(object) = object_ref.upgrade() else {
                return Err(Errno::EFAULT);
            };
            // A delayed request can cross a provider-serialized replacement.
            // The old reply cannot fail the new generation or leave its
            // joiners asleep. Re-enter through the mapping and EOF checks.
            if admitted_seq.is_some() && admitted_seq != object.managed().map(|m| m.seq) {
                object.abandon_page_in(page, generation);
                object.abandon_optional_fills(page, generation, pages);
                return Ok(());
            }
            match result {
                Ok(0) if object.page_ready(page) => {
                    let filled = if pages > 1 {
                        let filled = object.ready_prefix(page, pages);
                        trace_forward_fill(page, pages, filled, size);
                        filled
                    } else {
                        pages
                    };
                    map(
                        process, cr2, write, object_id, page, space, mapping, access, filled,
                    )
                    .then_some(())
                    .ok_or(Errno::EFAULT)
                }
                Ok(status) => {
                    scope.finish(5, status);
                    let dying = *process.state.lock() != crate::process::ProcessState::Running;
                    if dying || status == i32::from(Errno::EINTR.0) {
                        object.abandon_page_in(page, generation);
                        object.abandon_optional_fills(page, generation, pages);
                        return Err(Errno::EINTR);
                    }
                    note_fault_kind(if status == i32::from(raven_abi::errno::Errno::ENXIO.0) {
                        FAULT_PAGE_BUS_ADDR
                    } else {
                        FAULT_PAGE_BUS_OBJ
                    });
                    object.fail_page(page, generation);
                    Err(Errno::EFAULT)
                }
                Err(error) => {
                    scope.finish(5, i32::from(error.0));
                    object.abandon_optional_fills(page, generation, pages);
                    // A cancelled client request is not a provider failure. Keep the page
                    // available for surviving waiters; a terminal transport error is.
                    let dying = *process.state.lock() != crate::process::ProcessState::Running;
                    if dying || matches!(error, Errno::EINTR | Errno::ESRCH) {
                        object.abandon_page_in(page, generation);
                    } else {
                        note_fault_kind(FAULT_PAGE_BUS_OBJ);
                        object.fail_page(page, generation);
                    }
                    Err(if error == Errno::EINTR {
                        error
                    } else {
                        Errno::EFAULT
                    })
                }
            }
        }
    }
}

/// Companion to the opt-in leaf census. Count accepted forward windows on
/// a separate run from timings, without adding per-page output by default.
fn trace_forward_fill(page: u64, offered: u8, filled: u8, size: u64) {
    static SAMPLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
    if !crate::memory::uspace::trace_file_leaves()
        || SAMPLES
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < 64).then(|| count.saturating_add(1))
            })
            .is_err()
    {
        return;
    }
    let bytes = size
        .saturating_sub(page.saturating_mul(crate::memory::frame::PAGE_SIZE))
        .min(u64::from(filled).saturating_mul(crate::memory::frame::PAGE_SIZE));
    kprintln!("file-fill: page={page} offer={offered} fill={filled} bytes={bytes}");
}

/// Publish the terminal pager fault kind for the arch fault handler to deliver.
fn note_fault_kind(kind: u32) {
    if let Some(thread) = crate::sched::current_thread() {
        thread.fault_kind.store(kind, Ordering::Release);
    }
}

/// Re-acquire the address space and map the supplied page.
#[allow(clippy::too_many_arguments)]
fn map(
    process: &Arc<Process>,
    cr2: u64,
    write: bool,
    object_id: u64,
    page: u64,
    space: u64,
    mapping: u64,
    access: raven_pager::FaultAccess,
    filled: u8,
) -> bool {
    let mut guard = process.address_space.lock();
    let Some(address_space) = guard.as_mut() else {
        return false;
    };
    let result = address_space.map_pager_page(cr2, write, object_id, page, space, mapping, access);
    if matches!(result, Ok(Some(_))) && !write && filled != 0 {
        address_space.note_file_fill(mapping, cr2, filled);
    }
    drop(guard);
    match result {
        Ok(Some((start, len))) => {
            // The fault path must not wait for a remote acknowledgement under the lock. Honor
            // the retirement result: a failed shootdown leaves a stale leaf, so the fault is
            // fail-stopped instead of being reported as resolved (VF-13 TLB row).
            crate::sched::smp::shootdown::flush_range(start, len)
        }
        Ok(None) => true,
        Err(_) => false,
    }
}

const VF13_FAULT_VA: u64 = 0x5000_0000;
const VF13_FLAG_VA: u64 = 0x6000_0000;
const VF13_HELD_VA: u64 = 0x6000_1000;

/// Hold a read completion until the fixture's writer publishes the COW flag.
///
/// The guest maps the flag page before it faults, so the copy is a present anonymous page and
/// cannot recurse into the pager. The bound keeps a broken fixture from hanging QEMU; the case
/// then fails on the missing value rather than on the kernel.
fn vf13_wait() {
    kprintln!("vf13: read completion held");
    // Publish the held state for the child scenarios before waiting for the release flag, so the
    // child downgrades or unmaps the VMA only while this completion is genuinely held.
    if let Ok(held) = UserSlice::new(VF13_HELD_VA, 4) {
        let _ = crate::usercopy::copy_to_user(held, &1u32.to_le_bytes());
    }
    for _ in 0..100_000_000u64 {
        let Ok(source) = UserSlice::new(VF13_FLAG_VA, 4) else {
            return;
        };
        let mut word = [0u8; 4];
        if crate::usercopy::copy_from_user(&mut word, source).is_ok()
            && u32::from_le_bytes(word) != 0
        {
            return;
        }
        core::hint::spin_loop();
    }
}

/// Write one dirty page back through the pager after the address-space lock is released.
///
/// Exactly one caller owns a writeback. A caller that finds another writeback in flight joins it
/// and reports its terminal result instead of returning success. Every owner exit path, including
/// a transport error or cancellation, publishes that terminal result and wakes the page.
pub fn page_out(
    process: &Arc<Process>,
    object: &raven_kmem::Shared<MemObject>,
    page: u64,
) -> Result<(), Errno> {
    let scope = crate::syscall::dtrace::context::PagerScope::begin(2, object.id());
    let result = page_out_traced(process, object, page, &scope);
    if let Err(error) = &result {
        scope.finish(5, i32::from(error.0));
    }
    result
}

fn page_out_traced(
    process: &Arc<Process>,
    object: &raven_kmem::Shared<MemObject>,
    page: u64,
    scope: &crate::syscall::dtrace::context::PagerScope,
) -> Result<(), Errno> {
    match object.begin_page_out(page) {
        PageOut::Exhausted => Err(Errno::EOVERFLOW),
        PageOut::Clean => {
            scope.branch(1);
            scope.finish(2, 0);
            Ok(())
        }
        PageOut::Wait => {
            scope.branch(2);
            let saved = crate::syscall::dtrace::context::wait_for(scope.tag(), 3);
            let result = object.wait_page_out(page);
            crate::syscall::dtrace::context::wait_restore(saved);
            if result.is_ok() {
                scope.finish(3, 0);
            }
            result
        }
        PageOut::Send(generation) => {
            scope.branch(3);
            let result = if let Some(managed) = object.managed() {
                let Some(server) = object.pager_process() else {
                    object.page_out_fail(page, generation);
                    return Err(Errno::EIO);
                };
                let packet = raven_pager::managed::ManagedPacket::page_out(
                    managed.key,
                    managed.backing,
                    managed.seq,
                    page,
                    managed.lease,
                );
                crate::ipc::router::managed_call_key(
                    process,
                    server,
                    packet,
                    object.clone(),
                    generation,
                    object.content_size(),
                )
            } else {
                crate::ipc::router::pager_call(process, object, page, raven_pager::PAGE_OUT)
            };
            match result {
                Ok(0) => {
                    object.page_out_done(page, generation);
                    scope.finish(4, 0);
                    Ok(())
                }
                _ => {
                    object.page_out_fail(page, generation);
                    Err(Errno::EIO)
                }
            }
        }
    }
}
