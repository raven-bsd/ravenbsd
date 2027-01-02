// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host conformance harness that compiles the production kernel frame allocator directly.
//!
//! The kernel binary has no host test target, so this crate supplies the small kernel seams
//! (`sync`, `sched`, `time`, logging and allocator metadata) and includes
//! `kernel/src/memory/frame.rs` unchanged. Tests drive the real construction, ownership,
//! rejection and duplicate-release interfaces on a synthetic physical arena.

#![cfg_attr(not(test), allow(dead_code))]

extern crate alloc;
extern crate self as raven_bootinfo;
extern crate self as raven_pager;

use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::alloc::System;
use std::cell::RefCell;
use std::time::Instant;

/// A memory-map kind matching the boot-info contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryKind {
    Usable,
    LoaderReclaimable,
    AcpiReclaimable,
}

impl MemoryKind {
    const fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::Usable),
            1 => Some(Self::LoaderReclaimable),
            3 => Some(Self::AcpiReclaimable),
            _ => None,
        }
    }
}

/// A boot memory-map region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryRegion {
    pub base: u64,
    pub len: u64,
    pub kind: u32,
    pub reserved: u32,
}

impl MemoryRegion {
    pub const fn end(&self) -> Option<u64> {
        self.base.checked_add(self.len)
    }

    pub const fn kind(&self) -> Option<MemoryKind> {
        MemoryKind::from_raw(self.kind)
    }
}

/// Pager residency seam used by the allocator pressure accounting.
pub mod residency {
    pub fn watermarks(_usable: u64, _cpus: usize) -> (u64, u64) {
        (0, 0)
    }
}

/// Managed-pager seam used by read-ahead pressure checks.
pub mod managed {
    pub const MAX_FILL_PAGES: u8 = 8;
}

/// Host model of the kernel IRQ spin lock with re-entrancy and held-lock detection.
pub mod sync {
    use super::*;
    use core::cell::UnsafeCell;
    use core::ops::{Deref, DerefMut};

    thread_local! {
        static HELD: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    }

    /// True when the current thread currently holds a frame-allocator lock.
    pub fn allocation_forbidden() -> bool {
        HELD.with(|held| !held.borrow().is_empty())
    }

    /// Host IRQ spin lock.
    pub struct IrqSpinLock<T> {
        locked: AtomicBool,
        data: UnsafeCell<T>,
    }

    // SAFETY: the lock serializes access and the data is moved between threads under the lock.
    unsafe impl<T: Send> Sync for IrqSpinLock<T> {}

    impl<T> IrqSpinLock<T> {
        /// Create an unlocked lock.
        pub const fn new(value: T) -> Self {
            Self {
                locked: AtomicBool::new(false),
                data: UnsafeCell::new(value),
            }
        }

        /// Acquire the lock.
        pub fn lock(&self) -> IrqGuard<'_, T> {
            let key = self as *const Self as usize;
            HELD.with(|held| {
                assert!(
                    !held.borrow().contains(&key),
                    "host frame lock recursively acquired on one thread"
                );
            });
            while self
                .locked
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                core::hint::spin_loop();
            }
            HELD.with(|held| held.borrow_mut().push(key));
            IrqGuard { lock: self }
        }

        /// Try to acquire the lock without spinning.
        pub fn try_lock(&self) -> Option<IrqGuard<'_, T>> {
            let key = self as *const Self as usize;
            if self
                .locked
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                return None;
            }
            HELD.with(|held| held.borrow_mut().push(key));
            Some(IrqGuard { lock: self })
        }
    }

    /// Guard returned by [`IrqSpinLock::lock`].
    pub struct IrqGuard<'a, T> {
        lock: &'a IrqSpinLock<T>,
    }

    impl<T> Deref for IrqGuard<'_, T> {
        type Target = T;

        fn deref(&self) -> &T {
            // SAFETY: the guard proves exclusive access.
            unsafe { &*self.lock.data.get() }
        }
    }

    impl<T> DerefMut for IrqGuard<'_, T> {
        fn deref_mut(&mut self) -> &mut T {
            // SAFETY: the guard proves exclusive access.
            unsafe { &mut *self.lock.data.get() }
        }
    }

    impl<T> Drop for IrqGuard<'_, T> {
        fn drop(&mut self) {
            let key = self.lock as *const IrqSpinLock<T> as usize;
            HELD.with(|held| {
                let mut held = held.borrow_mut();
                let position = held
                    .iter()
                    .rposition(|entry| *entry == key)
                    .expect("dropping unheld host lock");
                held.remove(position);
            });
            self.lock.locked.store(false, Ordering::Release);
        }
    }
}

/// Host logging seam matching the kernel's root-exported macro and test mutex.
pub mod log {
    #[macro_export]
    macro_rules! kprintln {
        ($($arg:tt)*) => {{
            let _ = format_args!($($arg)*);
        }};
    }

    pub type SpinMutex<T> = crate::sync::IrqSpinLock<T>;
}

/// Scheduler/CPU seams.
pub mod sched {
    pub mod smp {
        use core::cell::Cell;

        pub const MAX_CPUS: usize = 64;

        pub fn online_cpus() -> usize {
            1
        }

        pub mod percpu {
            use super::*;

            thread_local! {
                static CPU: Cell<usize> = const { Cell::new(0) };
            }

            pub fn this_cpu() -> usize {
                CPU.with(Cell::get)
            }

            pub fn set_this_cpu(cpu: usize) {
                CPU.with(|slot| slot.set(cpu));
            }
        }
    }
}

/// Monotonic host clock.
pub mod time {
    use super::*;

    static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

    pub fn now_ns() -> u64 {
        let origin = ORIGIN.get_or_init(Instant::now);
        u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}

/// Minimal retirement-authority seams for the production frame module.
pub mod memory {
    pub mod table_retire {
        use core::marker::PhantomData;

        /// Test-constructible stand-in for the production private release authority.
        pub struct TableReleaseAuthority {
            context: crate::frame::RetirementTraceContext,
        }

        impl TableReleaseAuthority {
            pub const fn test_authority() -> Self {
                Self {
                    context: crate::frame::RetirementTraceContext::new(0x1000, 7, 42),
                }
            }

            pub(crate) const fn trace_context(&self) -> crate::frame::RetirementTraceContext {
                self.context
            }
        }

        /// Stand-in for the production retirement teardown authority.
        pub struct RetirementDetachAuthority<'a> {
            _private: PhantomData<&'a ()>,
            context: crate::frame::RetirementTraceContext,
        }

        impl<'a> RetirementDetachAuthority<'a> {
            pub(crate) const fn test_new() -> Self {
                Self {
                    _private: PhantomData,
                    context: crate::frame::RetirementTraceContext::new(0x1000, 7, 42),
                }
            }

            pub(crate) const fn trace_context(&self) -> crate::frame::RetirementTraceContext {
                self.context
            }
        }
    }

    pub mod paging {
        /// Stand-in for the production removal detach authority.
        pub struct RemovalDetachAuthority {
            _private: (),
        }

        impl RemovalDetachAuthority {
            pub(crate) const fn test_new() -> Self {
                Self { _private: () }
            }
        }
    }
}

/// Global allocation guard used by the rejection-path regression.
struct GuardedAlloc;

static GUARD_ALLOCATIONS: AtomicBool = AtomicBool::new(false);
static GUARD_VIOLATIONS: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for GuardedAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if GUARD_ALLOCATIONS.load(Ordering::Acquire) && sync::allocation_forbidden() {
            GUARD_VIOLATIONS.fetch_add(1, Ordering::AcqRel);
        }
        // SAFETY: the caller upholds the global allocator contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller passes an allocation from this allocator.
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if GUARD_ALLOCATIONS.load(Ordering::Acquire) && sync::allocation_forbidden() {
            GUARD_VIOLATIONS.fetch_add(1, Ordering::AcqRel);
        }
        // SAFETY: the caller upholds the global allocator contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if GUARD_ALLOCATIONS.load(Ordering::Acquire) && sync::allocation_forbidden() {
            GUARD_VIOLATIONS.fetch_add(1, Ordering::AcqRel);
        }
        // SAFETY: the caller upholds the global allocator contract.
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: GuardedAlloc = GuardedAlloc;

/// Arm allocation-under-frame-lock detection.
pub fn arm_allocation_guard() {
    GUARD_VIOLATIONS.store(0, Ordering::Release);
    GUARD_ALLOCATIONS.store(true, Ordering::Release);
}

/// Disarm allocation-under-frame-lock detection and return observed violations.
pub fn disarm_allocation_guard() -> usize {
    GUARD_ALLOCATIONS.store(false, Ordering::Release);
    GUARD_VIOLATIONS.load(Ordering::Acquire)
}

#[path = "../../../../kernel/src/memory/frame.rs"]
pub mod frame;

/// Public facade over the production frame allocator's crate-visible test surface.
pub mod facade {
    use super::frame;
    pub use super::memory::paging::RemovalDetachAuthority;
    pub use super::memory::table_retire::{RetirementDetachAuthority, TableReleaseAuthority};

    pub type KernelPhysAddr = frame::PhysAddr;
    pub use frame::{
        FrameRejectionKind, FreeBatchResult, FreeError, RETIREMENT_TRACE_CAPACITY,
        RETIREMENT_TRACE_NO_TARGET, RETIREMENT_TRACE_RANGE_FRAME, RejectedFrameBatch,
        RejectedTableBatch, RetirementEvent, RetirementEventKind, RetirementTraceContext,
        TableToken,
    };

    pub const fn phys(address: u64) -> KernelPhysAddr {
        frame::PhysAddr(address)
    }

    pub struct TraceMailbox(frame::RetirementTraceMailbox);

    impl TraceMailbox {
        pub fn new() -> Self {
            Self(frame::RetirementTraceMailbox::new())
        }

        pub fn store(&self, context: RetirementTraceContext, sequence: u64) {
            self.0.store(context, sequence);
        }

        pub fn load(&self, sequence: u64) -> Option<RetirementTraceContext> {
            self.0.load(sequence)
        }
    }

    impl Default for TraceMailbox {
        fn default() -> Self {
            Self::new()
        }
    }

    pub fn init(
        hhdm: u64,
        base: u64,
        len: u64,
    ) -> Result<frame::FrameStats, frame::FrameInitError> {
        let map = [super::MemoryRegion {
            base,
            len,
            kind: 0,
            reserved: 0,
        }];
        frame::init_in_direct_map(hhdm, &map, frame::DirectMap::new(base, base + len))
    }

    pub fn set_percpu_enabled(enabled: bool) {
        frame::set_percpu_enabled(enabled);
    }

    pub fn alloc_frame() -> Option<KernelPhysAddr> {
        frame::alloc_frame()
    }

    pub fn arm_retirement_trace() {
        frame::arm_retirement_trace();
    }

    pub fn disarm_retirement_trace() {
        frame::disarm_retirement_trace();
    }

    pub fn retirement_trace_lost() -> u64 {
        frame::retirement_trace_lost()
    }

    pub fn take_retirement_events(out: &mut Vec<RetirementEvent>) -> u64 {
        frame::take_retirement_events(out)
    }

    pub fn validate_retirement_operation(
        events: &[RetirementEvent],
        operation: u64,
        frame: u64,
    ) -> Result<(), &'static str> {
        frame::validate_retirement_operation(events, operation, frame)
    }

    pub fn record_retirement_event(
        context: RetirementTraceContext,
        frame: KernelPhysAddr,
        kind: RetirementEventKind,
        detail: u64,
    ) {
        frame::record_retirement_event(context, frame, kind, detail);
    }

    pub fn record_retirement_target_event(
        context: RetirementTraceContext,
        frame: KernelPhysAddr,
        kind: RetirementEventKind,
        detail: u64,
        target: u64,
    ) {
        frame::record_retirement_target_event(context, frame, kind, detail, target);
    }

    pub fn free_frame(phys: KernelPhysAddr) -> Result<(), FreeError> {
        frame::free_frame(phys)
    }

    pub fn free_batch(frames: &[KernelPhysAddr]) -> FreeBatchResult {
        frame::free_batch(frames)
    }

    pub fn quarantine_table_frame(phys: KernelPhysAddr) -> bool {
        frame::quarantine_table_frame(phys)
    }

    pub fn test_arm_release_rejection(count: u64) {
        frame::test_arm_release_rejection(count);
    }

    pub fn test_disarm_release_rejection() {
        frame::test_disarm_release_rejection();
    }

    pub fn test_arm_unlinked_release_rejection(count: u64) {
        frame::test_arm_unlinked_release_rejection(count);
    }

    pub fn test_disarm_unlinked_release_rejection() {
        frame::test_disarm_unlinked_release_rejection();
    }

    pub fn test_arm_release_allocator_rejection(error: FreeError) {
        frame::test_arm_release_allocator_rejection(error);
    }

    pub fn test_disarm_release_allocator_rejection() {
        frame::test_disarm_release_allocator_rejection();
    }

    pub fn test_arm_unlinked_allocator_rejection(error: FreeError) {
        frame::test_arm_unlinked_allocator_rejection(error);
    }

    pub fn test_disarm_unlinked_allocator_rejection() {
        frame::test_disarm_unlinked_allocator_rejection();
    }

    pub fn free_range(base: u64, len: u64) -> u64 {
        frame::free_range(base, len)
    }
    pub fn alloc_contiguous_range(
        pages: u64,
        align_pages: u64,
        min_frame: u64,
        max_frame: u64,
    ) -> Option<KernelPhysAddr> {
        frame::alloc_contiguous_range(pages, align_pages, min_frame, max_frame)
    }

    pub fn reclaim_reserved_range(base: u64, len: u64) -> u64 {
        frame::reclaim_reserved_range(base, len)
    }

    pub fn local_stats() -> (u64, u64, u64, usize) {
        frame::local_stats()
    }

    pub fn stats() -> frame::FrameStats {
        frame::stats()
    }

    pub fn release_authority() -> TableReleaseAuthority {
        TableReleaseAuthority::test_authority()
    }

    pub fn release_table_frames(
        authority: &TableReleaseAuthority,
        frames: &[KernelPhysAddr],
    ) -> (usize, RejectedTableBatch) {
        frame::release_table_frames(authority, frames)
    }

    pub fn alloc_zeroed_table_frame() -> Option<(KernelPhysAddr, TableToken)> {
        frame::alloc_zeroed_table_frame()
    }

    pub fn mark_table_live(phys: KernelPhysAddr, token: TableToken) -> bool {
        frame::mark_table_live(phys, token)
    }

    pub fn admit_table_frame(
        phys: KernelPhysAddr,
        token: TableToken,
    ) -> Result<TableToken, (KernelPhysAddr, TableToken)> {
        frame::admit_table_frame(phys, token)
    }

    pub fn rollback_admitted_frame(
        phys: KernelPhysAddr,
        token: TableToken,
    ) -> Result<TableToken, (KernelPhysAddr, TableToken)> {
        frame::rollback_admitted_frame(phys, token)
    }

    pub fn publish_admitted_frame(phys: KernelPhysAddr, token: TableToken) -> bool {
        frame::publish_admitted_frame(phys, token)
    }

    pub fn mark_table_detached(
        authority: &RetirementDetachAuthority<'_>,
        phys: KernelPhysAddr,
    ) -> Option<TableToken> {
        frame::mark_table_detached(authority, phys)
    }

    pub fn mark_table_detached_for_removal(
        authority: &RemovalDetachAuthority,
        phys: KernelPhysAddr,
    ) -> Option<TableToken> {
        frame::mark_table_detached_for_removal(authority, phys)
    }

    pub fn test_detach_table(phys: KernelPhysAddr) -> Option<TableToken> {
        let authority = RetirementDetachAuthority::test_new();
        frame::mark_table_detached(&authority, phys)
    }

    pub fn test_removal_detach_authority() -> RemovalDetachAuthority {
        RemovalDetachAuthority::test_new()
    }

    pub fn mark_table_reattached(phys: KernelPhysAddr, token: TableToken) -> bool {
        frame::mark_table_reattached(phys, token)
    }

    pub fn free_unlinked_table_frame(
        phys: KernelPhysAddr,
        token: TableToken,
    ) -> Result<(), (FreeError, TableToken)> {
        frame::free_unlinked_table_frame(phys, token)
    }

    pub fn is_table_frame(phys: KernelPhysAddr) -> bool {
        frame::is_table_frame(phys)
    }
}

const _: () = {
    assert!(core::mem::size_of::<MemoryRegion>() == 24);
};
