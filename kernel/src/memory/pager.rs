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
use raven_pager::{PAGE_IN, PageIn, PageOut};
use raven_usercopy::UserSlice;

use crate::kprintln;

use crate::memory::uspace::PagerFault;
use crate::process::Process;
use crate::process::handle::MemObject;

/// Resolve a pager fault; returns true when the faulting instruction can be retried.
pub fn service(process: &Arc<Process>, fault: PagerFault) -> bool {
    let PagerFault {
        object,
        page,
        cr2,
        write,
        space,
        mapping,
        access,
    } = fault;
    let object_id = object.id();
    match object.begin_page_in(page) {
        PageIn::Present => {
            // The page became present before this caller owned a PageIn: the fault needed no
            // object I/O, so it is a minor fault (NetBSD `uvm_fault_lower` present-page path).
            process.usage.minflt.fetch_add(1, Ordering::AcqRel);
            map(process, cr2, write, object_id, page, space, mapping, access)
        }
        // Every remaining outcome attempts or waits on pager I/O; NetBSD `uvm_fault_lower_io`
        // increments `ru_majflt` at that point, before the object get.
        PageIn::Failed => {
            process.usage.majflt.fetch_add(1, Ordering::AcqRel);
            false
        }
        PageIn::Wait => {
            process.usage.majflt.fetch_add(1, Ordering::AcqRel);
            // A failed page is terminal: the wait predicate only accepts an in-flight PageIn,
            // so a fault that arrives after the failure wake returns EIO instead of enqueuing.
            object.wait_page_in(page).is_ok() && {
                if cr2 == VF13_FAULT_VA
                    && access == raven_pager::FaultAccess::Read
                    && crate::memory::paging::cmdline()
                        .split_ascii_whitespace()
                        .any(|token| token == "s17-vf13-token")
                {
                    vf13_wait();
                }
                map(process, cr2, write, object_id, page, space, mapping, access)
            }
        }
        PageIn::Send => {
            process.usage.majflt.fetch_add(1, Ordering::AcqRel);
            let result = crate::ipc::router::pager_call(process, &object, page, PAGE_IN);
            match result {
                Ok(0) if object.page_ready(page) => {
                    map(process, cr2, write, object_id, page, space, mapping, access)
                }
                _ => {
                    object.fail_page(page);
                    false
                }
            }
        }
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
) -> bool {
    let mut guard = process.address_space.lock();
    let Some(address_space) = guard.as_mut() else {
        return false;
    };
    let result = address_space.map_pager_page(cr2, write, object_id, page, space, mapping, access);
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
pub fn page_out(process: &Arc<Process>, object: &Arc<MemObject>, page: u64) -> Result<(), Errno> {
    match object.begin_page_out(page) {
        PageOut::Clean => Ok(()),
        PageOut::Wait => object.wait_page_out(page),
        PageOut::Send(generation) => {
            let result =
                crate::ipc::router::pager_call(process, object, page, raven_pager::PAGE_OUT);
            match result {
                Ok(0) => {
                    object.page_out_done(page, generation);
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
