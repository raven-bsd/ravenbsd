// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Software page-table reader lifetime.
//!
//! Hardware page-table walks are covered by the architecture TLB invalidation and shootdown
//! completion. A software walker that reads descriptors through the direct map is not: it can
//! retain a child-table physical address in a register, take a TLB shootdown interrupt, return
//! from that interrupt, and only then dereference the child. Releasing the detached child on the
//! strength of the TLB acknowledgement alone would therefore let the allocator reuse the frame
//! underneath the resumed software walker.
//!
//! The x86-64 usercopy leaf walk is the only live user-tree software walk that does not hold the
//! address-space mutex; the other software walks (fault resolution, capture, mapping and
//! teardown walks) hold that mutex through their final descriptor read, which excludes table
//! detachment. The ordinary, prepared and robust-futex usercopy contexts all reach this walker.
//! It enters [`TableReaderGuard`] before reading the root and exits only after its final
//! descriptor read. Readers publish a per-CPU depth and the global reader epoch at entry. Before
//! a detached table frame is returned to the frame allocator, [`quiesce_readers`] advances the
//! epoch and waits until no CPU still has an active reader that entered under an older epoch.
//! Readers that enter after the advance observe the cleared parent links (the epoch
//! release/acquire pair orders the tree mutation before their descriptor reads) and do not delay
//! reclamation.
//!
//! The guard performs only atomic operations. It is safe for interruptible callers and for
//! non-interruptible readers such as fault handling or the robust-futex temporary-root walk; it
//! never takes the address-space mutex, so it cannot invert the usercopy/fault lock order. Kernel
//! threads are cooperative while inside a reader, so the guard's CPU identity and active depth
//! remain stable until the final table dereference.
//!
//! A reader must not block, sleep, yield or invoke an operation that can schedule while the guard
//! is live. The three descriptor-walk users in this tree (`user_range_user_accessible`, the
//! prepared usercopy path and the robust-futex temporary-root walk) are non-blocking walks.

#[cfg(target_arch = "x86_64")]
use core::sync::atomic::AtomicBool;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

#[cfg(target_arch = "x86_64")]
use raven_rmm::PhysAddr;

use crate::sched::MAX_CPUS;

struct CpuReaderState {
    depth: AtomicU32,
    epoch: AtomicU64,
}

impl CpuReaderState {
    const fn new() -> Self {
        Self {
            depth: AtomicU32::new(0),
            epoch: AtomicU64::new(0),
        }
    }
}

static CPU_READERS: [CpuReaderState; MAX_CPUS] = [const { CpuReaderState::new() }; MAX_CPUS];
static READER_EPOCH: AtomicU64 = AtomicU64::new(1);

/// An active software page-table reader section.
///
/// The guard must be entered before the first descriptor read and dropped after the final
/// descriptor read of the walk. It records the CPU and outermost epoch; nested readers on the
/// same CPU share the outer epoch and delay reclamation until the outermost reader exits.
#[cfg(target_arch = "x86_64")]
#[must_use = "a software page-table reader must remain registered through its final table dereference"]
pub(crate) struct TableReaderGuard {
    cpu: usize,
}

#[cfg(target_arch = "x86_64")]
impl TableReaderGuard {
    /// Publish this CPU as a software page-table reader.
    #[inline]
    pub(crate) fn enter() -> Self {
        let cpu = crate::sched::smp::percpu::this_cpu();
        if let Some(slot) = CPU_READERS.get(cpu) {
            let previous = slot.depth.fetch_add(1, Ordering::SeqCst);
            if previous == 0 {
                // Load the epoch after publishing depth. A concurrent reclaimer either sees the
                // depth and waits (its target is newer than this epoch) or has already advanced
                // the epoch, in which case this acquire load also observes every link cleared
                // before that release.
                let epoch = READER_EPOCH.load(Ordering::SeqCst);
                slot.epoch.store(epoch, Ordering::Release);
            }
        }
        Self { cpu }
    }
}

#[cfg(target_arch = "x86_64")]
impl Drop for TableReaderGuard {
    fn drop(&mut self) {
        if let Some(slot) = CPU_READERS.get(self.cpu) {
            let previous = slot.depth.fetch_sub(1, Ordering::SeqCst);
            debug_assert!(previous > 0, "page-table reader depth underflow");
        }
    }
}

/// Wait until every software reader that could have observed an older parent link has exited.
///
/// Callers invoke this only after the parent links have been cleared and the hardware completion
/// requirement has been satisfied. The epoch advance is released after the link stores, so a
/// reader that starts after this point observes the cleared tree through its acquire epoch load
/// and does not block reclamation.
/// Drain old readers and publish the departure in the current retirement operation's trace.
pub(crate) fn quiesce_readers_with_context(context: crate::memory::frame::RetirementTraceContext) {
    let _scope = crate::memory::frame::enter_retirement_trace_context(context);
    quiesce_readers();
}

pub(crate) fn quiesce_readers() {
    #[cfg(target_arch = "x86_64")]
    let trace = TRACE_ENABLED.load(Ordering::Acquire);
    #[cfg(target_arch = "x86_64")]
    if trace {
        QUIESCE_STARTED.fetch_add(1, Ordering::Release);
    }
    let target = READER_EPOCH.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    let online = crate::sched::smp::online_cpus();
    let mut reported = false;
    loop {
        let mut waiting = false;
        let mut cpu = 0usize;
        while cpu < online {
            if let Some(slot) = CPU_READERS.get(cpu)
                && slot.depth.load(Ordering::SeqCst) != 0
            {
                let epoch = slot.epoch.load(Ordering::SeqCst);
                // Signed modular comparison keeps the epoch check correct across wrap.
                if (epoch.wrapping_sub(target) as i64) < 0 {
                    waiting = true;
                    break;
                }
            }
            cpu = cpu.saturating_add(1);
        }
        if !waiting {
            break;
        }
        #[cfg(target_arch = "x86_64")]
        if trace && !reported {
            reported = true;
            QUIESCE_WAITED.fetch_add(1, Ordering::Release);
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = &mut reported;
        core::hint::spin_loop();
    }
    #[cfg(target_arch = "x86_64")]
    if trace {
        QUIESCE_DONE.fetch_add(1, Ordering::Release);
    }
    crate::memory::frame::record_retirement_event(
        crate::memory::frame::current_retirement_trace_context(),
        crate::memory::frame::PhysAddr(crate::memory::frame::RETIREMENT_TRACE_RANGE_FRAME),
        crate::memory::frame::RetirementEventKind::ReaderDeparture,
        target,
    );
}

/// Test-only visibility for the deterministic KM01-A01 selftest. Production releases keep the
/// trace flag false and pay one relaxed load per quiesce.
#[cfg(target_arch = "x86_64")]
static TRACE_ENABLED: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "x86_64")]
static QUIESCE_STARTED: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "x86_64")]
static QUIESCE_WAITED: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "x86_64")]
static QUIESCE_DONE: AtomicU64 = AtomicU64::new(0);

/// Reset and enable the selftest quiesce trace.
#[cfg(target_arch = "x86_64")]
pub(crate) fn trace_arm() {
    QUIESCE_STARTED.store(0, Ordering::Release);
    QUIESCE_WAITED.store(0, Ordering::Release);
    QUIESCE_DONE.store(0, Ordering::Release);
    TRACE_ENABLED.store(true, Ordering::Release);
}

/// Disable and reset the selftest quiesce trace.
#[cfg(target_arch = "x86_64")]
pub(crate) fn trace_disarm() {
    TRACE_ENABLED.store(false, Ordering::Release);
    QUIESCE_STARTED.store(0, Ordering::Release);
    QUIESCE_WAITED.store(0, Ordering::Release);
    QUIESCE_DONE.store(0, Ordering::Release);
}

/// Snapshot `(started, waited, done)` for the quiesce trace.
#[cfg(target_arch = "x86_64")]
pub(crate) fn trace_snapshot() -> (u64, u64, u64) {
    (
        QUIESCE_STARTED.load(Ordering::Acquire),
        QUIESCE_WAITED.load(Ordering::Acquire),
        QUIESCE_DONE.load(Ordering::Acquire),
    )
}

/// Selftest hook: pause immediately before the software walker dereferences `target`.
///
/// The hook is compiled into the kernel for deterministic live-object verification but stays
/// completely inactive while the target is zero. It runs on the reader CPU and spins inside the
/// active reader section, allowing another CPU to detach the table, complete a TLB shootdown and
/// observe that allocator release is still gated on this reader's departure.
#[cfg(target_arch = "x86_64")]
static PAUSE_TARGET: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "x86_64")]
static PAUSE_ENTERED: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "x86_64")]
static PAUSE_RELEASE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "x86_64")]
static PAUSE_TIMED_OUT: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "x86_64")]
const PAUSE_SPINS: u64 = 4_000_000_000;

/// Arm the selftest pause for the next descriptor read of `target`.
#[cfg(target_arch = "x86_64")]
pub(crate) fn arm_reader_pause(target: PhysAddr) {
    PAUSE_ENTERED.store(false, Ordering::Release);
    PAUSE_RELEASE.store(false, Ordering::Release);
    PAUSE_TIMED_OUT.store(false, Ordering::Release);
    PAUSE_TARGET.store(target.0, Ordering::Release);
}

/// Disarm any pending selftest pause.
#[cfg(target_arch = "x86_64")]
pub(crate) fn disarm_reader_pause() {
    PAUSE_TARGET.store(0, Ordering::Release);
    PAUSE_RELEASE.store(true, Ordering::Release);
}

/// True once the armed pause has reached its pre-child read point.
#[cfg(target_arch = "x86_64")]
pub(crate) fn pause_entered() -> bool {
    PAUSE_ENTERED.load(Ordering::Acquire)
}

/// Release a paused reader.
#[cfg(target_arch = "x86_64")]
pub(crate) fn release_reader_pause() {
    PAUSE_RELEASE.store(true, Ordering::Release);
}

/// True when the pause hit its bounded spin limit without a test release.
#[cfg(target_arch = "x86_64")]
pub(crate) fn pause_timed_out() -> bool {
    PAUSE_TIMED_OUT.load(Ordering::Acquire)
}

/// Called by the production software walker before a table's first descriptor is read.
#[inline]
#[cfg(target_arch = "x86_64")]
pub(crate) fn before_table_read(phys: PhysAddr) {
    let target = PAUSE_TARGET.load(Ordering::Acquire);
    if target == 0 || target != phys.0 {
        return;
    }
    if PAUSE_TARGET
        .compare_exchange(phys.0, 0, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    PAUSE_ENTERED.store(true, Ordering::Release);
    let mut spins = 0u64;
    while !PAUSE_RELEASE.load(Ordering::Acquire) {
        spins = spins.saturating_add(1);
        if spins >= PAUSE_SPINS {
            PAUSE_TIMED_OUT.store(true, Ordering::Release);
            break;
        }
        core::hint::spin_loop();
    }
}
