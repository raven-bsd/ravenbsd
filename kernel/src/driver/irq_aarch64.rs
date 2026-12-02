// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Interrupt objects on GICv2 (QEMU `virt` and the Pi 4 GIC-400).
//!
//! An `Irq` owns one shared peripheral interrupt (SPI). The object keeps the line masked until
//! the first `IRQ_WAIT` (or `IRQ_ACK`), masks a level line again after every delivery, and
//! releases the SPI claim when the last handle closes. GICv2 has no MSI/MSI-X routing on these
//! boards, so `IRQ_CREATE(MSI|MSIX)` reports `EOPNOTSUPP` instead of inventing a vector ABI.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};

use crate::arch::aarch64::gic;
use crate::event;
use crate::process::{self, handle::Object};
use crate::sched;
use crate::sched::wait::WaitQueue;
use crate::syscall::SyscallFrame;
use crate::time;

/// `IRQ_CREATE` kinds.
pub const IRQ_LEGACY: u32 = 1;
/// `IRQ_CREATE` kinds.
pub const IRQ_MSI: u32 = 2;
/// `IRQ_CREATE` kinds.
pub const IRQ_MSIX: u32 = 3;

/// Live interrupt objects (S69 cleanup evidence).
static LIVE_IRQS: AtomicU64 = AtomicU64::new(0);

/// Number of live interrupt objects across all processes.
pub fn live_objects() -> u64 {
    LIVE_IRQS.load(Ordering::Acquire)
}

/// Highest SPI id the GICv2 distributor can carry.
const MAX_SPI: u32 = 1020;
/// Registry slots (one per possible interrupt id).
const SLOTS: usize = MAX_SPI as usize;
/// Registry value between claim and publication.
const CLAIMED: u64 = 1;
/// Priority used for every driver line.
const PRIORITY: u8 = 0xa0;

/// One claimed SPI's shared state.
///
/// The GIC handler reaches this through the registry's raw pointer; a waiter holds its own
/// `Arc` so closing the last handle can still run [`Irq::drop`] and wake the waiter.
struct SpiState {
    spi: u32,
    level: bool,
    armed: AtomicBool,
    pending: AtomicU64,
    closed: AtomicBool,
    /// Threads blocked in `IRQ_WAIT` on this line, keyed `(0, spi)` as on x86-64.
    waiters: WaitQueue,
}

impl SpiState {
    fn take_pending(&self) -> Option<usize> {
        let count = self.pending.swap(0, Ordering::AcqRel);
        usize::try_from(count).ok().filter(|count| *count > 0)
    }
}

/// One interrupt source a driver can wait on.
pub struct Irq {
    state: Arc<SpiState>,
    /// Resource release already happened (explicit process-exit retire or `Drop`).
    retired: AtomicBool,
}

impl Irq {
    /// Stable watcher key shared with the IRQ_CREATE registration (the SPI state allocation).
    pub(crate) fn event_key(&self) -> u64 {
        Arc::as_ptr(&self.state) as usize as u64
    }

    /// Firings accumulated since the last wait/ack.
    pub fn pending(&self) -> u64 {
        self.state.pending.load(Ordering::Acquire)
    }

    /// Process-exit wait sweeper.
    ///
    /// The dying thread may be the only holder of this object's `Arc`; without this sweep the
    /// waiter would stay queued, the object would never drop and the SPI claim would leak.
    /// Other processes waiting on the same shared interrupt stay queued.
    pub(crate) fn wake_process(&self, process_id: u64) {
        let _ = self.state.waiters.wake_process(process_id);
    }

    /// Release the SPI claim once.
    ///
    /// aarch64 `IRQ_WAIT` polls and keeps only an `Arc<SpiState>`, but a process-exit sweep still
    /// retires the claim so a line is immediately reusable even if a stale object reference
    /// survives on an abandoned stack.
    pub(crate) fn retire(&self) {
        if !self.retired.swap(true, Ordering::AcqRel) {
            self.release_resources();
            LIVE_IRQS.fetch_sub(1, Ordering::AcqRel);
        }
    }

    fn release_resources(&self) {
        let spi = self.state.spi;
        self.state.closed.store(true, Ordering::Release);
        // A blocked waiter revalidates `closed` and its handle after the wake and returns EIO.
        let _ = self.state.waiters.wake_all();
        let _ = gic::disable(spi);
        let _ = gic::clear_pending(spi);
        let published = Arc::as_ptr(&self.state) as u64;
        {
            // The handler runs on the boot CPU with IRQs masked; masking them here makes the
            // registry clear and the object release one critical section from the handler's
            // view. A handler already in flight has completed before this process context runs.
            let _guard = crate::sync::critical();
            if let Some(slot) = slot(spi) {
                let _ = slot.compare_exchange(published, 0, Ordering::AcqRel, Ordering::Acquire);
            }
        }
    }
}

impl Drop for Irq {
    fn drop(&mut self) {
        self.retire();
    }
}

/// The raw owner registry. Zero is free, [`CLAIMED`] is a creation in progress, any other value
/// is the published `SpiState` pointer.
static OWNERS: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];

fn slot(spi: u32) -> Option<&'static AtomicU64> {
    OWNERS.get(usize::try_from(spi).ok()?)
}

/// Handle a claimed SPI from the interrupt vector.
///
/// Returns false when the line is unclaimed; the vector then masks it and counts the event.
pub fn handle_spi(spi: u32) -> bool {
    let Some(slot) = slot(spi) else {
        return false;
    };
    let published = slot.load(Ordering::Acquire);
    if published == 0 || published == CLAIMED {
        return false;
    }
    // SAFETY: `published` was installed by `create` before the source could fire, and `Drop`
    // clears the slot with interrupts masked on the delivery CPU before releasing the object.
    let state = unsafe { &*(published as *const SpiState) };
    if state.level {
        // Storm prevention: a level line is masked before EOI and stays masked until IRQ_ACK.
        let _ = gic::disable(spi);
    }
    state.pending.fetch_add(1, Ordering::AcqRel);
    let _ = state.waiters.wake_one(0, u64::from(spi));
    event::notify_source(published);
    true
}

/// Report and clear the interrupt-context counters. Process context only.
pub fn flush_spurious() {
    crate::arch::aarch64::irq::flush_spurious();
}

/// `irq_create(root_dev, kind, number, flags) -> Handle`.
pub fn create(frame: &SyscallFrame) -> Result<usize, Errno> {
    flush_spurious();
    let caller = process::current().ok_or(Errno::ESRCH)?;
    super::require_root(&caller, Handle(frame.rdi as u32))?;
    let kind = u32::try_from(frame.rsi).map_err(|_| Errno::EINVAL)?;
    let number = u32::try_from(frame.rdx).map_err(|_| Errno::EINVAL)?;

    match kind {
        IRQ_LEGACY => {
            // The ABI's fourth argument travels in r10; r8 and r9 are ignored.
            if frame.r10 != 0 {
                return Err(Errno::EINVAL);
            }
            if !gic::is_spi(number) {
                return Err(Errno::EINVAL);
            }
            let route = crate::arch::aarch64::fdt::spi_route(number);
            if route.active_low {
                // GIC-400 SPIs are wired active-high; an active-low tree flag would need a
                // board-level inverter or a different controller, neither of which exists here.
                return Err(Errno::EINVAL);
            }
            let slot = slot(number).ok_or(Errno::EINVAL)?;
            if slot
                .compare_exchange(0, CLAIMED, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return Err(Errno::EBUSY);
            }
            let configured = gic::set_priority(number, PRIORITY).is_ok()
                // CPU 0 is the boot CPU index; the GIC driver converts it to ITARGETSR mask 1.
                && gic::set_target(number, 0).is_ok()
                && gic::configure_spi(number, route.level).is_ok()
                && gic::disable(number).is_ok()
                && gic::clear_pending(number).is_ok();
            if !configured {
                slot.store(0, Ordering::Release);
                return Err(Errno::EINVAL);
            }
            let state = Arc::new(SpiState {
                spi: number,
                level: route.level,
                armed: AtomicBool::new(false),
                pending: AtomicU64::new(0),
                closed: AtomicBool::new(false),
                waiters: WaitQueue::new(),
            });
            slot.store(Arc::as_ptr(&state) as u64, Ordering::Release);
            let irq = Arc::new(Irq {
                state,
                retired: AtomicBool::new(false),
            });
            LIVE_IRQS.fetch_add(1, Ordering::AcqRel);
            let rights = Rights::READ.union(Rights::DUP).union(Rights::TRANSFER);
            Ok(caller.handles.lock().insert(Object::Irq(irq), rights)?.0 as usize)
        }
        IRQ_MSI | IRQ_MSIX => Err(Errno::EOPNOTSUPP),
        _ => Err(Errno::EINVAL),
    }
}

/// `irq_wait(irq, timeout_ns) -> count`.
pub fn wait(frame: &SyscallFrame) -> Result<usize, Errno> {
    flush_spurious();
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let handle = Handle(frame.rdi as u32);
    let timeout_ns = frame.rsi;
    let state = {
        let handles = caller.handles.lock();
        match handles.get(handle, Rights::READ)? {
            Object::Irq(irq) => Arc::clone(&irq.state),
            _ => return Err(Errno::EBADF),
        }
    };
    // A line stays masked until its first wait (or ack), then each ack re-arms it.
    if !state.armed.swap(true, Ordering::AcqRel) {
        gic::enable(state.spi).map_err(|_| Errno::EINVAL)?;
    }
    let thread_id = sched::current_thread()
        .map(|thread| thread.id)
        .ok_or(Errno::ESRCH)?;
    let deadline = (timeout_ns != 0).then(|| time::now_ns().saturating_add(timeout_ns));
    loop {
        if state.closed.load(Ordering::Acquire)
            || caller.handles.lock().get(handle, Rights::READ).is_err()
        {
            return Err(Errno::EIO);
        }
        if let Some(count) = state.take_pending() {
            return Ok(count);
        }
        if let Some(deadline) = deadline
            && time::now_ns() >= deadline
        {
            return Ok(0);
        }
        let token = sched::begin_block()?;
        if let Some(deadline) = deadline {
            sched::add_sleep(token, deadline, Errno::ETIMEDOUT.to_ret());
        }
        // The condition runs under the wait-queue lock, so a firing either publishes `pending`
        // before this enqueue (the condition sees it and does not sleep) or finds the waiter
        // queued and wakes it (GICv2 delivery in `handle_spi`).
        let queued = state.waiters.enqueue_if(0, u64::from(state.spi), || {
            Ok(state.pending.load(Ordering::Acquire) == 0
                && !state.closed.load(Ordering::Acquire))
        });
        match queued {
            Ok(true) => {
                let status = sched::block_current();
                state.waiters.remove(0, u64::from(state.spi), thread_id);
                sched::end_block(token);
                if status == Errno::ETIMEDOUT.to_ret() {
                    return Ok(0);
                }
            }
            Ok(false) => {
                sched::end_block(token);
            }
            Err(error) => {
                sched::end_block(token);
                return Err(error);
            }
        }
    }
}

/// `irq_ack(irq) -> 0`.
pub fn ack(frame: &SyscallFrame) -> Result<usize, Errno> {
    flush_spurious();
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let handle = Handle(frame.rdi as u32);
    let state = {
        let handles = caller.handles.lock();
        match handles.get(handle, Rights::READ)? {
            Object::Irq(irq) => Arc::clone(&irq.state),
            _ => return Err(Errno::EBADF),
        }
    };
    if state.closed.load(Ordering::Acquire) {
        return Err(Errno::EIO);
    }
    state.armed.store(true, Ordering::Release);
    // A level source may have set the GIC pending bit again while the line was masked; drop it
    // before re-arming so the next wait starts from a clean edge/level.
    let _ = gic::clear_pending(state.spi);
    gic::enable(state.spi).map_err(|_| Errno::EINVAL)?;
    Ok(0)
}
