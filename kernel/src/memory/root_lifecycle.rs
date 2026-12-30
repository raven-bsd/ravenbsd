// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Page-table root lifetime protocol shared by the schedulers and MMU switch paths.
//!
//! Each live user root is registered with the lifetime table and receives an opaque
//! [`RootIncarnation`] token. Every activation, retirement and deferred-operation lease validates
//! that token, so a stale request cannot cross release and a recycled physical frame receives a
//! fresh incarnation that cannot inherit an old retirement marker.
//!
//! A root has three relevant lifetimes that must overlap safely:
//!
//! * an activation transition (`begin_activation` through `complete_activation`), during which
//!   both the outgoing root and the incoming root remain represented until the hardware switch
//!   and its required synchronization complete;
//! * an active current root installed on a CPU, including the scheduler handoff interval between
//!   selecting the next thread and completing the architectural switch;
//! * a deferred operation lease (`lease_root`) that keeps a root incarnation alive while a
//!   completion or shootdown is pending; and
//! * a temporary activation borrow (`borrow_root`) that refuses retirement of both the borrowed
//!   target and the saved root until the temporary installation has been restored and released.
//!
//! All lifetime state mutations and snapshot queries are serialized by one short IRQ-safe spin
//! interlock. Every acquisition saves and masks local interrupts before spinning and releases
//! the lock before restoring the caller's prior interrupt state, so an interruptible critical-
//! section owner cannot deadlock against a timer-driven scheduler `try_steal` that waits on a
//! contending CPU's scheduler slot.
//! Retirement first marks the root's registered incarnation retiring, which refuses new
//! activations and leases. It then waits for in-progress switches to reach architectural
//! completion, proves the explicit inactive state under the marker, and invalidates the old
//! incarnation before the physical root frames are returned to the allocator. A root that remains
//! referenced is quarantined fail-stop: its retired marker/incarnation slot is retained forever.
//!
//! The same interlock provides shootdown target snapshots: a CPU switching into a root remains
//! visible as an incoming target until completion publishes it, and a CPU switching away remains
//! visible as current until the hardware switch completes. A shooter therefore either targets the
//! CPU or the entrant's lock acquire orders its hardware installation after the page-table changes.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Maximum CPUs tracked by the per-CPU root state.
pub const MAX_CPUS: usize = 64;
/// Maximum registered root incarnations. Registration fails closed when exhausted.
pub const MAX_ROOTS: usize = 1024;
/// Maximum distinct roots with outstanding deferred-operation leases.
pub const MAX_LEASE_SLOTS: usize = 256;

const SLOT_BITS: u32 = 10;
const SLOT_MASK: u64 = (1u64 << SLOT_BITS) - 1;
const GENERATION_MASK: u64 = (1u64 << (64 - SLOT_BITS)) - 1;
const ENTRY_STATE_MASK: u64 = 0xfff;
const ENTRY_STATE_ACTIVE: u64 = 1;
const ENTRY_STATE_RETIRING: u64 = 2;
const ENTRY_PHYS_MASK: u64 = !ENTRY_STATE_MASK;

#[cfg(not(test))]
type LifecycleLock = crate::sync::IrqSpinLock<()>;
#[cfg(not(test))]
type LifecycleGuard<'a> = crate::sync::IrqGuard<'a, ()>;

/// Host-test backend modelling the kernel `IrqSpinLock` save/mask/restore contract.
///
/// The production build uses `crate::sync::IrqSpinLock<()>` directly; the host model provides
/// the same per-CPU interrupt state semantics so the unit tests can prove mask/restore ordering
/// and nested already-disabled callers without a bare-metal target.
#[cfg(test)]
mod host_lock {
    use core::cell::Cell;
    use core::sync::atomic::{AtomicBool, Ordering};

    std::thread_local! {
        static IRQ_ENABLED: Cell<bool> = const { Cell::new(true) };
    }

    pub struct LifecycleLock {
        locked: AtomicBool,
    }

    impl LifecycleLock {
        pub const fn new(_value: ()) -> Self {
            Self {
                locked: AtomicBool::new(false),
            }
        }

        pub fn lock(&self) -> LifecycleGuard<'_> {
            let prior_irq_enabled = IRQ_ENABLED.with(|state| state.replace(false));
            while self
                .locked
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                core::hint::spin_loop();
            }
            LifecycleGuard {
                lock: self,
                prior_irq_enabled,
            }
        }
    }

    pub struct LifecycleGuard<'a> {
        lock: &'a LifecycleLock,
        prior_irq_enabled: bool,
    }

    impl Drop for LifecycleGuard<'_> {
        fn drop(&mut self) {
            // Release the lock before restoring the caller's interrupt state.
            self.lock.locked.store(false, Ordering::Release);
            IRQ_ENABLED.with(|state| state.set(self.prior_irq_enabled));
        }
    }

    pub fn irq_enabled() -> bool {
        IRQ_ENABLED.with(Cell::get)
    }

    pub fn set_irq_enabled(enabled: bool) {
        IRQ_ENABLED.with(|state| state.set(enabled));
    }
}

#[cfg(test)]
type LifecycleLock = host_lock::LifecycleLock;
#[cfg(test)]
type LifecycleGuard<'a> = host_lock::LifecycleGuard<'a>;

/// Opaque identity of one registered root incarnation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootIncarnation(u64);

impl RootIncarnation {
    /// No incarnation.
    pub const NONE: Self = Self(0);

    /// Raw representation for interior-mutable carriers.
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Reconstruct from its raw representation.
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// True when the value is the none sentinel.
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }

    fn encode(slot: usize, generation: u64) -> Self {
        let slot_bits = u64::try_from(slot).unwrap_or(u64::MAX) & SLOT_MASK;
        Self(((generation & GENERATION_MASK) << SLOT_BITS) | slot_bits)
    }

    fn slot(self) -> Option<usize> {
        if self.0 == 0 {
            return None;
        }
        let index = usize::try_from(self.0 & SLOT_MASK).ok()?;
        (index < MAX_ROOTS).then_some(index)
    }

    fn generation(self) -> u64 {
        (self.0 >> SLOT_BITS) & GENERATION_MASK
    }
}

/// A root registration could not be created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistrationError {
    /// The root frame address was zero/invalid.
    InvalidRoot,
    /// The physical root already has a live or retiring incarnation.
    AlreadyRegistered,
    /// Every registered-root slot is occupied.
    Capacity,
}

/// A root activation was refused. A refused activation must not change the hardware root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivationError {
    /// The incoming root incarnation has a live retirement marker.
    Retiring,
    /// The incarnation token is stale, free, or names a different physical root.
    Stale,
    /// A root switch is already in progress on this CPU.
    Busy,
    /// The CPU index is outside `MAX_CPUS`.
    InvalidCpu,
}

/// A root retirement marker could not be installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetirementError {
    /// The root was zero/invalid or the token was the none sentinel.
    InvalidRoot,
    /// The incarnation token is stale/free or names a different physical root.
    Stale,
    /// The root already has a retirement marker.
    AlreadyRetiring,
}

struct RootSlot {
    generation: AtomicU64,
    /// `phys | state`, or zero when the slot is free.
    entry: AtomicU64,
    /// Temporary activation borrows that refuse retirement while live.
    borrows: AtomicU32,
    /// Object mappings pinned by deferred destruction to block backing reuse.
    mappings_pinned: AtomicBool,
}

impl RootSlot {
    const fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            entry: AtomicU64::new(0),
            borrows: AtomicU32::new(0),
            mappings_pinned: AtomicBool::new(false),
        }
    }
}

struct CpuRootState {
    current_root: AtomicU64,
    current_incarnation: AtomicU64,
    incoming_root: AtomicU64,
    incoming_incarnation: AtomicU64,
    transitioning: AtomicBool,
    handoff: AtomicBool,
}

impl CpuRootState {
    const fn new() -> Self {
        Self {
            current_root: AtomicU64::new(0),
            current_incarnation: AtomicU64::new(0),
            incoming_root: AtomicU64::new(0),
            incoming_incarnation: AtomicU64::new(0),
            transitioning: AtomicBool::new(false),
            handoff: AtomicBool::new(false),
        }
    }
}

struct LeaseSlot {
    incarnation: AtomicU64,
    refs: AtomicU64,
}

impl LeaseSlot {
    const fn new() -> Self {
        Self {
            incarnation: AtomicU64::new(0),
            refs: AtomicU64::new(0),
        }
    }
}

/// The root lifetime state machine. A kernel static and host-test local instances use the same
/// implementation; instances are independent.
pub struct RootLifecycle {
    cpus: [CpuRootState; MAX_CPUS],
    roots: [RootSlot; MAX_ROOTS],
    state_lock: LifecycleLock,
    leases: [LeaseSlot; MAX_LEASE_SLOTS],
}

impl RootLifecycle {
    /// Construct an empty lifecycle state.
    pub const fn new() -> Self {
        Self {
            cpus: [const { CpuRootState::new() }; MAX_CPUS],
            roots: [const { RootSlot::new() }; MAX_ROOTS],
            state_lock: LifecycleLock::new(()),
            leases: [const { LeaseSlot::new() }; MAX_LEASE_SLOTS],
        }
    }

    fn align(root: u64) -> u64 {
        root & !0xfff
    }

    fn lock_guard(&self) -> LifecycleGuard<'_> {
        self.state_lock.lock()
    }

    fn slot_live_locked(&self, incarnation: RootIncarnation) -> Option<(usize, u64, u64)> {
        let index = incarnation.slot()?;
        let slot = self.roots.get(index)?;
        if slot.generation.load(Ordering::SeqCst) != incarnation.generation() {
            return None;
        }
        let entry = slot.entry.load(Ordering::SeqCst);
        let state = entry & ENTRY_STATE_MASK;
        if state != ENTRY_STATE_ACTIVE && state != ENTRY_STATE_RETIRING {
            return None;
        }
        Some((index, entry & ENTRY_PHYS_MASK, state))
    }

    /// Register a freshly allocated physical root and return its unique incarnation token.
    pub fn register_root(&self, root: u64) -> Result<RootIncarnation, RegistrationError> {
        let root = Self::align(root);
        if root == 0 {
            return Err(RegistrationError::InvalidRoot);
        }
        let guard = self.lock_guard();
        let mut free = None;
        let mut index = 0usize;
        while index < MAX_ROOTS {
            if let Some(slot) = self.roots.get(index) {
                let entry = slot.entry.load(Ordering::SeqCst);
                let state = entry & ENTRY_STATE_MASK;
                if (state == ENTRY_STATE_ACTIVE || state == ENTRY_STATE_RETIRING)
                    && (entry & ENTRY_PHYS_MASK) == root
                {
                    drop(guard);
                    return Err(RegistrationError::AlreadyRegistered);
                }
                if entry == 0
                    && slot.borrows.load(Ordering::SeqCst) == 0
                    && !slot.mappings_pinned.load(Ordering::SeqCst)
                    && free.is_none()
                {
                    free = Some(index);
                }
            }
            index = index.saturating_add(1);
        }
        let Some(index) = free else {
            drop(guard);
            return Err(RegistrationError::Capacity);
        };
        let Some(slot) = self.roots.get(index) else {
            drop(guard);
            return Err(RegistrationError::Capacity);
        };
        let old = slot.generation.load(Ordering::SeqCst);
        let mut generation = old.wrapping_add(1) & GENERATION_MASK;
        if generation == 0 {
            generation = 1;
        }
        slot.generation.store(generation, Ordering::SeqCst);
        slot.entry
            .store(root | ENTRY_STATE_ACTIVE, Ordering::SeqCst);
        drop(guard);
        Ok(RootIncarnation::encode(index, generation))
    }

    /// Validate that `incarnation` is a live/registered incarnation for `root`.
    #[allow(dead_code)]
    pub fn validate_binding(&self, root: u64, incarnation: RootIncarnation) -> bool {
        let root = Self::align(root);
        let guard = self.lock_guard();
        let valid = self
            .slot_live_locked(incarnation)
            .is_some_and(|(_, phys, _)| phys == root);
        drop(guard);
        valid
    }

    /// Validate that `incarnation` is an ACTIVE (non-retiring) incarnation for `root`.
    pub fn validate_active_binding(&self, root: u64, incarnation: RootIncarnation) -> bool {
        let root = Self::align(root);
        let guard = self.lock_guard();
        let valid = self
            .slot_live_locked(incarnation)
            .is_some_and(|(_, phys, state)| phys == root && state == ENTRY_STATE_ACTIVE);
        drop(guard);
        valid
    }

    /// Physical root address registered for `incarnation`, if the incarnation is live.
    pub fn registered_root(&self, incarnation: RootIncarnation) -> Option<u64> {
        let guard = self.lock_guard();
        let root = self.slot_live_locked(incarnation).map(|(_, phys, _)| phys);
        drop(guard);
        root
    }

    /// Establish the initial current root and incarnation of a CPU during boot before the
    /// scheduler publishes the first thread context.
    pub fn initialize_current(&self, cpu: usize, root: u64, incarnation: RootIncarnation) -> bool {
        let root = Self::align(root);
        let Some(slot) = self.cpus.get(cpu) else {
            return false;
        };
        let guard = self.lock_guard();
        let valid = self
            .slot_live_locked(incarnation)
            .is_some_and(|(_, phys, state)| {
                phys == root && state == ENTRY_STATE_ACTIVE && root != 0
            });
        if !valid {
            drop(guard);
            return false;
        }
        let old_root = slot.current_root.load(Ordering::SeqCst);
        let old_incarnation = slot.current_incarnation.load(Ordering::SeqCst);
        if old_root == 0 {
            slot.current_root.store(root, Ordering::SeqCst);
            slot.current_incarnation
                .store(incarnation.raw(), Ordering::SeqCst);
            drop(guard);
            return true;
        }
        let same = old_root == root && old_incarnation == incarnation.raw();
        drop(guard);
        same
    }

    /// Mark the scheduler handoff interval before a CPU publishes a replacement and crosses the
    /// terminal handoff.
    pub fn begin_handoff(&self, cpu: usize, next_root: u64, next_incarnation: RootIncarnation) {
        let Some(slot) = self.cpus.get(cpu) else {
            return;
        };
        let guard = self.lock_guard();
        slot.incoming_root
            .store(Self::align(next_root), Ordering::SeqCst);
        slot.incoming_incarnation
            .store(next_incarnation.raw(), Ordering::SeqCst);
        slot.handoff.store(true, Ordering::SeqCst);
        drop(guard);
    }

    /// Complete the scheduler handoff after the architectural root switch and its publication
    /// boundary have finished.
    pub fn end_handoff(&self, cpu: usize) {
        if let Some(slot) = self.cpus.get(cpu) {
            let guard = self.lock_guard();
            slot.handoff.store(false, Ordering::SeqCst);
            if !slot.transitioning.load(Ordering::SeqCst) {
                slot.incoming_root.store(0, Ordering::SeqCst);
                slot.incoming_incarnation.store(0, Ordering::SeqCst);
            }
            drop(guard);
        }
    }

    /// Begin a hardware root transition to `(new_root, new_incarnation)`.
    ///
    /// The transition remains represented until [`Self::complete_activation`] is called after
    /// the hardware switch and its required synchronization. Retiring or stale incarnations and
    /// same-root activations of a retiring incarnation are refused before any transition state
    /// is changed.
    pub fn begin_activation(
        &self,
        cpu: usize,
        new_root: u64,
        new_incarnation: RootIncarnation,
    ) -> Result<Activation<'_>, ActivationError> {
        self.begin_activation_with_borrow(cpu, new_root, new_incarnation, None)
    }

    /// Begin an activation for an already-admitted temporary root borrower.
    ///
    /// Destruction intent marks a root retiring but must allow already-admitted borrowers to
    /// finish installing and restoring their roots before the owner is reclaimed. New unrelated
    /// activations remain refused; only a witness from the same lifecycle and root slot admits
    /// the transition while the retirement marker is pending.
    pub fn begin_borrowed_activation(
        &self,
        cpu: usize,
        new_root: u64,
        new_incarnation: RootIncarnation,
        borrower: &RootBorrow<'_>,
    ) -> Result<Activation<'_>, ActivationError> {
        self.begin_activation_with_borrow(cpu, new_root, new_incarnation, Some(borrower))
    }

    fn begin_activation_with_borrow(
        &self,
        cpu: usize,
        new_root: u64,
        new_incarnation: RootIncarnation,
        borrower: Option<&RootBorrow<'_>>,
    ) -> Result<Activation<'_>, ActivationError> {
        let new_root = Self::align(new_root);
        let Some(slot) = self.cpus.get(cpu) else {
            return Err(ActivationError::InvalidCpu);
        };
        let guard = self.lock_guard();
        if slot.transitioning.load(Ordering::SeqCst) {
            drop(guard);
            return Err(ActivationError::Busy);
        }
        let Some((index, registered_root, state)) = self.slot_live_locked(new_incarnation) else {
            drop(guard);
            return Err(ActivationError::Stale);
        };
        if registered_root != new_root || new_root == 0 {
            drop(guard);
            return Err(ActivationError::Stale);
        }
        let borrow_ok = match borrower {
            Some(borrow) => {
                let valid = borrow.issued_by_locked(self)
                    && borrow.slot == index
                    && borrow.root == new_root
                    && borrow.incarnation == new_incarnation
                    && self
                        .roots
                        .get(index)
                        .is_some_and(|slot| slot.borrows.load(Ordering::SeqCst) != 0);
                if !valid {
                    drop(guard);
                    return Err(ActivationError::Stale);
                }
                true
            }
            None => false,
        };
        if state == ENTRY_STATE_RETIRING && !borrow_ok {
            drop(guard);
            return Err(ActivationError::Retiring);
        }
        let old_root = slot.current_root.load(Ordering::SeqCst);
        let old_incarnation =
            RootIncarnation::from_raw(slot.current_incarnation.load(Ordering::SeqCst));
        if new_root == old_root {
            if old_incarnation != new_incarnation {
                drop(guard);
                return Err(ActivationError::Stale);
            }
            drop(guard);
            return Ok(Activation {
                lifecycle: self,
                cpu,
                old_root,
                new_root,
                old_incarnation,
                new_incarnation,
                changed: false,
                completed: false,
            });
        }
        slot.incoming_root.store(new_root, Ordering::SeqCst);
        slot.incoming_incarnation
            .store(new_incarnation.raw(), Ordering::SeqCst);
        slot.transitioning.store(true, Ordering::SeqCst);
        drop(guard);
        Ok(Activation {
            lifecycle: self,
            cpu,
            old_root,
            new_root,
            old_incarnation,
            new_incarnation,
            changed: true,
            completed: false,
        })
    }

    /// Publish an activation only after the architecture installation and synchronization have
    /// completed. The old root ceases to be current and the incoming root becomes current in
    /// this one publication boundary.
    pub fn complete_activation(&self, mut activation: Activation<'_>) {
        if activation.changed
            && let Some(slot) = self.cpus.get(activation.cpu)
        {
            let guard = self.lock_guard();
            slot.current_root
                .store(activation.new_root, Ordering::SeqCst);
            slot.current_incarnation
                .store(activation.new_incarnation.raw(), Ordering::SeqCst);
            slot.transitioning.store(false, Ordering::SeqCst);
            slot.incoming_root.store(0, Ordering::SeqCst);
            slot.incoming_incarnation.store(0, Ordering::SeqCst);
            drop(guard);
        }
        activation.completed = true;
    }

    /// Current published `(root, incarnation)` pair for `cpu`.
    ///
    /// Both values are read under the same lifecycle interlock so a temporary switch observes a
    /// consistent saved binding for borrowing and restoration.
    pub fn current_binding(&self, cpu: usize) -> Option<(u64, RootIncarnation)> {
        let slot = self.cpus.get(cpu)?;
        let guard = self.lock_guard();
        let root = slot.current_root.load(Ordering::SeqCst);
        let incarnation =
            RootIncarnation::from_raw(slot.current_incarnation.load(Ordering::SeqCst));
        drop(guard);
        (root != 0 && !incarnation.is_none()).then_some((root, incarnation))
    }

    /// Current published physical root for `cpu`, or zero when not initialized.
    pub fn current_root(&self, cpu: usize) -> u64 {
        if let Some(slot) = self.cpus.get(cpu) {
            let guard = self.lock_guard();
            let root = slot.current_root.load(Ordering::SeqCst);
            drop(guard);
            root
        } else {
            0
        }
    }

    /// Current published incarnation for `cpu`.
    pub fn current_incarnation(&self, cpu: usize) -> RootIncarnation {
        if let Some(slot) = self.cpus.get(cpu) {
            let guard = self.lock_guard();
            let incarnation =
                RootIncarnation::from_raw(slot.current_incarnation.load(Ordering::SeqCst));
            drop(guard);
            incarnation
        } else {
            RootIncarnation::NONE
        }
    }

    fn switch_in_progress_locked(&self, incarnation: RootIncarnation) -> bool {
        let raw = incarnation.raw();
        if raw == 0 {
            return false;
        }
        let mut cpu = 0usize;
        while cpu < MAX_CPUS {
            if let Some(slot) = self.cpus.get(cpu)
                && (slot.transitioning.load(Ordering::SeqCst)
                    || slot.handoff.load(Ordering::SeqCst))
                && (slot.current_incarnation.load(Ordering::SeqCst) == raw
                    || slot.incoming_incarnation.load(Ordering::SeqCst) == raw)
            {
                return true;
            }
            cpu = cpu.saturating_add(1);
        }
        false
    }

    /// Consistent snapshot of CPUs that currently run or are switching to/from `root`.
    ///
    /// The returned bitmask is taken under the same interlock as activation publication, so a
    /// shooter either observes the incoming CPU or the later hardware installation is ordered
    /// after the shooter's page-table changes.
    pub fn root_target_mask(&self, root: u64) -> u64 {
        let root = Self::align(root);
        if root == 0 {
            return 0;
        }
        let guard = self.lock_guard();
        let mut mask = 0u64;
        let mut cpu = 0usize;
        while cpu < MAX_CPUS {
            if let Some(slot) = self.cpus.get(cpu) {
                let switching = slot.transitioning.load(Ordering::SeqCst)
                    || slot.handoff.load(Ordering::SeqCst);
                let current = slot.current_root.load(Ordering::SeqCst) == root;
                let incoming = switching && slot.incoming_root.load(Ordering::SeqCst) == root;
                if (current || incoming)
                    && let Some(bit) = 1u64.checked_shl(u32::try_from(cpu).unwrap_or(u32::MAX))
                {
                    mask |= bit;
                }
            }
            cpu = cpu.saturating_add(1);
        }
        drop(guard);
        mask
    }

    /// True when an in-progress switch or handoff on any CPU still names the incarnation.
    pub fn switch_in_progress_references(&self, incarnation: RootIncarnation) -> bool {
        let guard = self.lock_guard();
        let referenced = self.switch_in_progress_locked(incarnation);
        drop(guard);
        referenced
    }

    /// Wait until every in-progress activation or scheduler handoff naming the incarnation has
    /// reached architectural completion. A silent CPU merely current without a switch in progress
    /// is not waited for; destruction observes it as referenced and quarantines instead.
    #[allow(dead_code)]
    pub fn wait_for_switch_departure(&self, incarnation: RootIncarnation) {
        self.wait_for_switch_departure_with(incarnation, || {});
    }

    /// Wait for switch departure while invoking `on_spin` once per observed in-progress scan.
    /// The production wait supplies a no-op observer; deterministic host tests use it to prove
    /// the waiter actually entered its loop before releasing the paused switch.
    pub fn wait_for_switch_departure_with(
        &self,
        incarnation: RootIncarnation,
        mut on_spin: impl FnMut(),
    ) {
        if incarnation.is_none() {
            return;
        }
        loop {
            // The spin uses atomic state reads without taking the lifecycle interlock, so a
            // departing CPU can always acquire it to publish `complete_activation`.
            if self.switch_in_progress_scan(incarnation) {
                note_departure_wait(incarnation);
                on_spin();
                core::hint::spin_loop();
                continue;
            }
            // Validate the quiet observation once under the lock before returning.
            if !self.switch_in_progress_references(incarnation) {
                return;
            }
        }
    }

    /// Wait until every temporary borrow on `incarnation` has been released.
    ///
    /// New borrows are refused once retirement intent is published, so the count is monotonic
    /// downward. The scan uses atomic state without taking the lifecycle interlock so the last
    /// borrower can always acquire it to release its guard.
    pub fn wait_for_borrow_drain(&self, incarnation: RootIncarnation) {
        self.wait_for_borrow_drain_with(incarnation, || {});
    }

    /// Wait for borrow drain while invoking `on_spin` once per observed live borrow scan.
    pub fn wait_for_borrow_drain_with(
        &self,
        incarnation: RootIncarnation,
        mut on_spin: impl FnMut(),
    ) {
        if incarnation.is_none() {
            return;
        }
        loop {
            if self.borrow_count_scan(incarnation) != 0 {
                on_spin();
                core::hint::spin_loop();
                continue;
            }
            let guard = self.lock_guard();
            let drained = self.slot_live_locked(incarnation).is_none()
                || !self.has_borrows_locked(incarnation);
            drop(guard);
            if drained {
                return;
            }
        }
    }

    fn borrow_count_scan(&self, incarnation: RootIncarnation) -> u32 {
        let Some(index) = incarnation.slot() else {
            return 0;
        };
        let Some(slot) = self.roots.get(index) else {
            return 0;
        };
        if slot.generation.load(Ordering::SeqCst) != incarnation.generation() {
            return 0;
        }
        slot.borrows.load(Ordering::SeqCst)
    }

    fn root_referenced_scan(&self, incarnation: RootIncarnation) -> bool {
        let raw = incarnation.raw();
        if raw == 0 {
            return false;
        }
        let mut cpu = 0usize;
        while cpu < MAX_CPUS {
            if let Some(slot) = self.cpus.get(cpu) {
                let switching = slot.transitioning.load(Ordering::SeqCst)
                    || slot.handoff.load(Ordering::SeqCst);
                if slot.current_incarnation.load(Ordering::SeqCst) == raw
                    || (switching && slot.incoming_incarnation.load(Ordering::SeqCst) == raw)
                {
                    return true;
                }
            }
            cpu = cpu.saturating_add(1);
        }
        false
    }

    /// Wait for deferred reclamation of a retiring root that encountered active borrows.
    ///
    /// Borrowers that were admitted before destruction intent finish and restore their roots;
    /// no fresh borrower or unrelated activation can enter while the marker is retiring. Once
    /// the last borrow drops, this also waits for every CPU current/incoming reference and
    /// in-progress switch away from the root so reclamation never races an installed root.
    pub fn wait_for_deferred_reclamation(&self, incarnation: RootIncarnation) {
        self.wait_for_deferred_reclamation_with(incarnation, || {});
    }

    /// Deterministic-observer variant of [`Self::wait_for_deferred_reclamation`].
    pub fn wait_for_deferred_reclamation_with(
        &self,
        incarnation: RootIncarnation,
        mut on_spin: impl FnMut(),
    ) {
        if incarnation.is_none() {
            return;
        }
        self.wait_for_borrow_drain_with(incarnation, &mut on_spin);
        self.wait_for_switch_departure_with(incarnation, &mut on_spin);
        loop {
            if self.root_referenced_scan(incarnation)
                || self.switch_in_progress_scan(incarnation)
                || self.borrow_count_scan(incarnation) != 0
            {
                on_spin();
                core::hint::spin_loop();
                continue;
            }
            let guard = self.lock_guard();
            let clear = self.slot_live_locked(incarnation).is_none()
                || (!self.root_referenced_locked(incarnation)
                    && !self.switch_in_progress_locked(incarnation)
                    && !self.has_borrows_locked(incarnation));
            drop(guard);
            if clear {
                return;
            }
        }
    }

    fn switch_in_progress_scan(&self, incarnation: RootIncarnation) -> bool {
        let raw = incarnation.raw();
        if raw == 0 {
            return false;
        }
        let mut cpu = 0usize;
        while cpu < MAX_CPUS {
            if let Some(slot) = self.cpus.get(cpu) {
                let switching = slot.transitioning.load(Ordering::SeqCst)
                    || slot.handoff.load(Ordering::SeqCst);
                if switching
                    && (slot.current_incarnation.load(Ordering::SeqCst) == raw
                        || slot.incoming_incarnation.load(Ordering::SeqCst) == raw)
                {
                    return true;
                }
            }
            cpu = cpu.saturating_add(1);
        }
        false
    }

    fn root_referenced_locked(&self, incarnation: RootIncarnation) -> bool {
        let raw = incarnation.raw();
        if raw == 0 {
            return false;
        }
        let mut cpu = 0usize;
        while cpu < MAX_CPUS {
            if let Some(slot) = self.cpus.get(cpu) {
                let switching = slot.transitioning.load(Ordering::SeqCst)
                    || slot.handoff.load(Ordering::SeqCst);
                if slot.current_incarnation.load(Ordering::SeqCst) == raw {
                    return true;
                }
                if switching && slot.incoming_incarnation.load(Ordering::SeqCst) == raw {
                    return true;
                }
            }
            cpu = cpu.saturating_add(1);
        }
        false
    }

    /// True when any CPU currently publishes the incarnation or an in-progress transition names
    /// it as the incoming root.
    #[allow(dead_code)]
    pub fn root_referenced(&self, incarnation: RootIncarnation) -> bool {
        let guard = self.lock_guard();
        let referenced = self.root_referenced_locked(incarnation);
        drop(guard);
        referenced
    }

    fn has_leases_locked(&self, incarnation: RootIncarnation) -> bool {
        let raw = incarnation.raw();
        if raw == 0 {
            return false;
        }
        let mut index = 0usize;
        while index < MAX_LEASE_SLOTS {
            if let Some(slot) = self.leases.get(index)
                && slot.incarnation.load(Ordering::SeqCst) == raw
                && slot.refs.load(Ordering::SeqCst) != 0
            {
                return true;
            }
            index = index.saturating_add(1);
        }
        false
    }

    /// Explicit inactive-state proof used after switch departure: the registered incarnation is
    /// valid, no CPU references it, no switch is in progress, no deferred lease and no temporary
    /// borrow retains it.
    pub fn root_inactive(&self, incarnation: RootIncarnation) -> bool {
        let guard = self.lock_guard();
        let valid = self.slot_live_locked(incarnation).is_some();
        let inactive = valid
            && !self.switch_in_progress_locked(incarnation)
            && !self.root_referenced_locked(incarnation)
            && !self.has_leases_locked(incarnation)
            && !self.has_borrows_locked(incarnation);
        drop(guard);
        inactive
    }

    /// True when `cpu` currently publishes the incarnation or is switching to/from it.
    #[allow(dead_code)]
    pub fn cpu_references_incarnation(&self, cpu: usize, incarnation: RootIncarnation) -> bool {
        let raw = incarnation.raw();
        if raw == 0 {
            return false;
        }
        let Some(slot) = self.cpus.get(cpu) else {
            return false;
        };
        let guard = self.lock_guard();
        let switching =
            slot.transitioning.load(Ordering::SeqCst) || slot.handoff.load(Ordering::SeqCst);
        let referenced = slot.current_incarnation.load(Ordering::SeqCst) == raw
            || (switching && slot.incoming_incarnation.load(Ordering::SeqCst) == raw);
        drop(guard);
        referenced
    }

    /// True when a retirement marker exists for the incarnation.
    #[allow(dead_code)]
    pub fn is_retiring(&self, incarnation: RootIncarnation) -> bool {
        let guard = self.lock_guard();
        let retiring = self
            .slot_live_locked(incarnation)
            .is_some_and(|(_, _, state)| state == ENTRY_STATE_RETIRING);
        drop(guard);
        retiring
    }

    /// Publish a retirement marker for `(root, incarnation)`.
    ///
    /// The marker keeps the registered slot occupied and rejects new activations/leases until
    /// [`Self::finish_retirement`] invalidates the incarnation. Abandoning the returned value
    /// intentionally retains the marker/incarnation for fail-stop quarantine.
    pub fn begin_retirement(
        &self,
        root: u64,
        incarnation: RootIncarnation,
    ) -> Result<Retirement<'_>, RetirementError> {
        if root == 0 || !root.is_multiple_of(0x1000) || incarnation.is_none() {
            return Err(RetirementError::InvalidRoot);
        }
        let guard = self.lock_guard();
        let Some((index, registered_root, state)) = self.slot_live_locked(incarnation) else {
            drop(guard);
            return Err(RetirementError::Stale);
        };
        if registered_root != root {
            drop(guard);
            return Err(RetirementError::Stale);
        }
        if state == ENTRY_STATE_RETIRING {
            drop(guard);
            return Err(RetirementError::AlreadyRetiring);
        }
        let had_borrows = self
            .roots
            .get(index)
            .is_some_and(|slot| slot.borrows.load(Ordering::SeqCst) != 0);
        if let Some(slot) = self.roots.get(index) {
            slot.entry
                .store(root | ENTRY_STATE_RETIRING, Ordering::SeqCst);
        }
        drop(guard);
        Ok(Retirement {
            _lifecycle: self,
            incarnation,
            root,
            had_borrows,
        })
    }

    /// Resume ownership of an existing retirement marker after a failed destruction attempt
    /// was contained and retried.
    ///
    /// Returns `None` unless the marker is live, retiring and physically matches `root`.
    pub fn resume_retirement(
        &self,
        root: u64,
        incarnation: RootIncarnation,
    ) -> Option<Retirement<'_>> {
        if root == 0 || !root.is_multiple_of(0x1000) || incarnation.is_none() {
            return None;
        }
        let root = Self::align(root);
        let guard = self.lock_guard();
        let (index, registered_root, state) = self.slot_live_locked(incarnation)?;
        if registered_root != root || state != ENTRY_STATE_RETIRING {
            return None;
        }
        let had_borrows = self
            .roots
            .get(index)
            .is_some_and(|slot| slot.borrows.load(Ordering::SeqCst) != 0);
        drop(guard);
        Some(Retirement {
            _lifecycle: self,
            incarnation,
            root,
            had_borrows,
        })
    }

    /// Invalidate and free the retirement marker after the old tree is safe.
    ///
    /// The slot becomes free while the old generation is retained; a future registration of the
    /// same physical frame allocates a new generation, so stale admission requests remain
    /// refused and the recycled frame cannot inherit this marker.
    pub fn finish_retirement(&self, retirement: Retirement<'_>) {
        let guard = self.lock_guard();
        if let Some((index, phys, state)) = self.slot_live_locked(retirement.incarnation)
            && phys == retirement.root
            && state == ENTRY_STATE_RETIRING
            && let Some(slot) = self.roots.get(index)
            && slot.borrows.load(Ordering::SeqCst) == 0
            && !slot.mappings_pinned.load(Ordering::SeqCst)
        {
            slot.entry.store(0, Ordering::SeqCst);
        }
        drop(guard);
    }

    fn has_borrows_locked(&self, incarnation: RootIncarnation) -> bool {
        self.slot_live_locked(incarnation)
            .and_then(|(index, _, _)| self.roots.get(index))
            .is_some_and(|slot| slot.borrows.load(Ordering::SeqCst) != 0)
    }

    /// Retain a temporary borrow on a live, active `(root, incarnation)` binding.
    ///
    /// The borrow keeps a temporary root installation's target and saved roots live without
    /// transferring address-space ownership. Retirement intent may be published while a borrow
    /// is held; it becomes a pending marker that refuses new borrows and admits only this
    /// borrower's witness-bound activation/restoration until the borrow drains. Returns `None`
    /// when the request is unaligned, stale, physically mismatched, retiring, or the borrow
    /// counter is exhausted.
    pub fn borrow_root<'a>(
        &'a self,
        root: u64,
        incarnation: RootIncarnation,
    ) -> Option<RootBorrow<'a>> {
        if root == 0 || !root.is_multiple_of(0x1000) || incarnation.is_none() {
            return None;
        }
        let root = Self::align(root);
        let guard = self.lock_guard();
        let (index, registered_root, state) = match self.slot_live_locked(incarnation) {
            Some(binding) => binding,
            None => {
                drop(guard);
                return None;
            }
        };
        if registered_root != root || state != ENTRY_STATE_ACTIVE {
            drop(guard);
            return None;
        }
        let slot = match self.roots.get(index) {
            Some(slot) => slot,
            None => {
                drop(guard);
                return None;
            }
        };
        let incremented = slot
            .borrows
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
                count.checked_add(1)
            })
            .is_ok();
        drop(guard);
        if !incremented {
            return None;
        }
        Some(RootBorrow {
            lifecycle: self,
            slot: index,
            root,
            incarnation,
        })
    }

    fn release_borrow(&self, slot: usize, incarnation: RootIncarnation) {
        let guard = self.lock_guard();
        if let Some(entry) = self.roots.get(slot)
            && entry.generation.load(Ordering::SeqCst) == incarnation.generation()
            && matches!(
                entry.entry.load(Ordering::SeqCst) & ENTRY_STATE_MASK,
                ENTRY_STATE_ACTIVE | ENTRY_STATE_RETIRING
            )
        {
            let old = entry.borrows.load(Ordering::SeqCst);
            debug_assert!(old > 0, "root borrow count underflow");
            entry.borrows.store(old.saturating_sub(1), Ordering::SeqCst);
        }
        drop(guard);
    }

    /// Number of live temporary borrows on the incarnation.
    pub fn borrow_count(&self, incarnation: RootIncarnation) -> u32 {
        let guard = self.lock_guard();
        let count = self
            .slot_live_locked(incarnation)
            .and_then(|(index, _, _)| {
                self.roots
                    .get(index)
                    .map(|slot| slot.borrows.load(Ordering::SeqCst))
            })
            .unwrap_or(0);
        drop(guard);
        count
    }

    /// True while any temporary activation borrow retains the incarnation.
    #[allow(dead_code)]
    pub fn has_borrows(&self, incarnation: RootIncarnation) -> bool {
        let guard = self.lock_guard();
        let held = self.has_borrows_locked(incarnation);
        drop(guard);
        held
    }

    /// Claim the per-space object-pinning marker for deferred destruction.
    ///
    /// Returns true only to the caller that transitions the marker from clear to set, so the
    /// mapping pins are added and released exactly once even across deferred wait and teardown.
    #[allow(dead_code)]
    pub fn claim_mapping_pin(&self, incarnation: RootIncarnation) -> bool {
        let guard = self.lock_guard();
        let Some((index, _, _)) = self.slot_live_locked(incarnation) else {
            drop(guard);
            return false;
        };
        let Some(slot) = self.roots.get(index) else {
            drop(guard);
            return false;
        };
        let claimed = !slot.mappings_pinned.swap(true, Ordering::SeqCst);
        drop(guard);
        claimed
    }

    /// Release the per-space object-pinning marker; true when the caller owned the claim.
    #[allow(dead_code)]
    pub fn release_mapping_pin(&self, incarnation: RootIncarnation) -> bool {
        let guard = self.lock_guard();
        let Some(index) = incarnation.slot() else {
            drop(guard);
            return false;
        };
        let Some(slot) = self.roots.get(index) else {
            drop(guard);
            return false;
        };
        let released = slot.generation.load(Ordering::SeqCst) == incarnation.generation()
            && slot.mappings_pinned.swap(false, Ordering::SeqCst);
        drop(guard);
        released
    }

    /// Retain a lease on the registered incarnation while a deferred operation uses its root.
    /// Returns `None` when the incarnation is stale, retiring, physically mismatched, or the
    /// bounded lease table is full.
    pub fn lease_root<'a>(
        &'a self,
        root: u64,
        incarnation: RootIncarnation,
    ) -> Option<RootLease<'a>> {
        let root = Self::align(root);
        if root == 0 || incarnation.is_none() {
            return None;
        }
        let guard = self.lock_guard();
        let Some((_, registered_root, state)) = self.slot_live_locked(incarnation) else {
            drop(guard);
            return None;
        };
        if registered_root != root {
            drop(guard);
            return None;
        }
        if state == ENTRY_STATE_RETIRING {
            drop(guard);
            return None;
        }
        let raw = incarnation.raw();
        let mut chosen = None;
        let mut index = 0usize;
        while index < MAX_LEASE_SLOTS {
            if let Some(slot) = self.leases.get(index) {
                if slot.incarnation.load(Ordering::SeqCst) == raw {
                    slot.refs.fetch_add(1, Ordering::SeqCst);
                    chosen = Some(index);
                    break;
                }
                if slot.incarnation.load(Ordering::SeqCst) == 0
                    && slot.refs.load(Ordering::SeqCst) == 0
                {
                    slot.incarnation.store(raw, Ordering::SeqCst);
                    slot.refs.store(1, Ordering::SeqCst);
                    chosen = Some(index);
                    break;
                }
            }
            index = index.saturating_add(1);
        }
        drop(guard);
        chosen.map(|slot| RootLease {
            lifecycle: self,
            slot,
            root,
            incarnation,
        })
    }

    fn release_lease(&self, slot: usize, incarnation: RootIncarnation) {
        let guard = self.lock_guard();
        if let Some(entry) = self.leases.get(slot)
            && entry.incarnation.load(Ordering::SeqCst) == incarnation.raw()
        {
            let old = entry.refs.load(Ordering::SeqCst);
            if old <= 1 {
                entry.refs.store(0, Ordering::SeqCst);
                entry.incarnation.store(0, Ordering::SeqCst);
            } else {
                entry.refs.store(old.saturating_sub(1), Ordering::SeqCst);
            }
        }
        drop(guard);
    }

    /// True while any deferred-operation lease retains the incarnation.
    #[allow(dead_code)]
    pub fn has_leases(&self, incarnation: RootIncarnation) -> bool {
        let guard = self.lock_guard();
        let held = self.has_leases_locked(incarnation);
        drop(guard);
        held
    }
}

impl Default for RootLifecycle {
    fn default() -> Self {
        Self::new()
    }
}

/// An in-progress activation transition. Dropping it without completion cancels the
/// representation without publishing the incoming root.
pub struct Activation<'a> {
    lifecycle: &'a RootLifecycle,
    cpu: usize,
    old_root: u64,
    new_root: u64,
    old_incarnation: RootIncarnation,
    new_incarnation: RootIncarnation,
    changed: bool,
    completed: bool,
}

#[allow(dead_code)]
impl Activation<'_> {
    /// CPU whose root is transitioning.
    pub fn cpu(&self) -> usize {
        self.cpu
    }

    /// Outgoing root (the current publication until completion).
    pub fn old_root(&self) -> u64 {
        self.old_root
    }

    /// Incoming root (not current until completion).
    pub fn new_root(&self) -> u64 {
        self.new_root
    }

    /// Outgoing incarnation.
    pub fn old_incarnation(&self) -> RootIncarnation {
        self.old_incarnation
    }

    /// Incoming incarnation.
    pub fn new_incarnation(&self) -> RootIncarnation {
        self.new_incarnation
    }

    /// True when the activation changes the hardware root.
    pub fn is_transition(&self) -> bool {
        self.changed
    }
}

impl Drop for Activation<'_> {
    fn drop(&mut self) {
        if self.changed
            && !self.completed
            && let Some(slot) = self.lifecycle.cpus.get(self.cpu)
        {
            let guard = self.lifecycle.lock_guard();
            if slot.incoming_incarnation.load(Ordering::SeqCst) == self.new_incarnation.raw()
                && slot.transitioning.load(Ordering::SeqCst)
            {
                slot.transitioning.store(false, Ordering::SeqCst);
                slot.incoming_root.store(0, Ordering::SeqCst);
                slot.incoming_incarnation.store(0, Ordering::SeqCst);
            }
            drop(guard);
        }
    }
}

/// A temporary kernel borrow of a live root incarnation.
///
/// Destruction intent may publish a pending retirement marker while this borrow is live; the
/// marker refuses fresh borrowers and unrelated activations, allows this borrower to restore
/// with its witness, and defers reclamation until the final borrow and CPU departure. Dropping
/// the borrow releases the exclusion and restores the caller's prior interrupt state.
#[allow(dead_code)]
pub struct RootBorrow<'a> {
    lifecycle: &'a RootLifecycle,
    slot: usize,
    root: u64,
    incarnation: RootIncarnation,
}

#[allow(dead_code)]
impl RootBorrow<'_> {
    /// Root kept alive by this borrow.
    pub fn root(&self) -> u64 {
        self.root
    }

    /// Incarnation kept alive by this borrow.
    pub fn incarnation(&self) -> RootIncarnation {
        self.incarnation
    }

    /// True when this borrow was issued by `lifecycle`.
    pub(crate) fn issued_by(&self, lifecycle: &RootLifecycle) -> bool {
        self.issued_by_locked(lifecycle)
    }

    fn issued_by_locked(&self, lifecycle: &RootLifecycle) -> bool {
        core::ptr::eq(self.lifecycle, lifecycle)
    }
}

impl Drop for RootBorrow<'_> {
    fn drop(&mut self) {
        self.lifecycle.release_borrow(self.slot, self.incarnation);
    }
}

/// A live retirement marker. It deliberately has no clearing `Drop`: abandoning it retains the
/// marker and keeps the incarnation unavailable for activation (fail-stop ownership).
pub struct Retirement<'a> {
    _lifecycle: &'a RootLifecycle,
    incarnation: RootIncarnation,
    root: u64,
    had_borrows: bool,
}

#[allow(dead_code)]
impl Retirement<'_> {
    /// Root retained by this marker.
    pub fn root(&self) -> u64 {
        self.root
    }

    /// Incarnation retained by this marker.
    pub fn incarnation(&self) -> RootIncarnation {
        self.incarnation
    }

    /// Wait for every in-progress switch away from this exclusively retired incarnation.
    pub fn wait_for_departure(&self) {
        self._lifecycle.wait_for_switch_departure(self.incarnation);
    }

    /// Inactive proof under this exclusive retirement marker (no CPU/switch/lease reference).
    pub fn root_inactive(&self) -> bool {
        self._lifecycle.root_inactive(self.incarnation)
    }

    /// True when retirement intent was published while temporary borrows were still live.
    pub fn had_borrows(&self) -> bool {
        self.had_borrows
    }

    /// Wait until every already-admitted borrow has been released.
    pub fn wait_for_borrow_drain(&self) {
        self._lifecycle.wait_for_borrow_drain(self.incarnation);
    }

    /// Wait for borrow drain and CPU departure before deferred reclamation.
    pub fn wait_for_deferred_reclamation(&self) {
        self._lifecycle
            .wait_for_deferred_reclamation(self.incarnation);
    }
}

/// A deferred-operation lease keeping a root incarnation alive until dropped.
pub struct RootLease<'a> {
    lifecycle: &'a RootLifecycle,
    slot: usize,
    root: u64,
    incarnation: RootIncarnation,
}

#[allow(dead_code)]
impl RootLease<'_> {
    /// Root kept alive by this lease.
    pub fn root(&self) -> u64 {
        self.root
    }

    /// Incarnation kept alive by this lease.
    pub fn incarnation(&self) -> RootIncarnation {
        self.incarnation
    }
}

impl Drop for RootLease<'_> {
    fn drop(&mut self) {
        self.lifecycle.release_lease(self.slot, self.incarnation);
    }
}

static WAIT_PROBE_INCARNATION: AtomicU64 = AtomicU64::new(0);
static WAIT_PROBE_SEEN: AtomicBool = AtomicBool::new(false);

/// Arm observation of the retirement departure spin for `incarnation`.
#[allow(dead_code)]
pub fn arm_departure_wait_probe(incarnation: RootIncarnation) {
    WAIT_PROBE_SEEN.store(false, Ordering::SeqCst);
    WAIT_PROBE_INCARNATION.store(incarnation.raw(), Ordering::SeqCst);
}

/// True once a retirement waited for switch departure on the armed incarnation.
#[allow(dead_code)]
pub fn departure_wait_seen() -> bool {
    WAIT_PROBE_SEEN.load(Ordering::Acquire)
}

/// Disarm the departure-wait observation.
#[allow(dead_code)]
pub fn disarm_departure_wait_probe() {
    WAIT_PROBE_INCARNATION.store(0, Ordering::SeqCst);
    WAIT_PROBE_SEEN.store(false, Ordering::SeqCst);
}

fn note_departure_wait(incarnation: RootIncarnation) {
    if WAIT_PROBE_INCARNATION.load(Ordering::Relaxed) == incarnation.raw() {
        WAIT_PROBE_SEEN.store(true, Ordering::Release);
    }
}

/// Switch phases exposed to bounded deterministic regression fixtures.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchStage {
    /// After the scheduler terminal handoff and before the architectural switch starts.
    AfterTerminalHandoff = 1,
    /// After activation transition publication and before hardware installation.
    TransitionPublished = 2,
    /// Immediately before the final architecture write/barrier sequence.
    BeforeFinalSync = 3,
    /// After the final architecture write/barrier sequence and before current publication.
    AfterFinalSync = 4,
}

static TEST_STAGE: AtomicU64 = AtomicU64::new(0);
static TEST_CPU: AtomicU64 = AtomicU64::new(u64::MAX);
static TEST_REACHED: AtomicBool = AtomicBool::new(false);
static TEST_RELEASE: AtomicBool = AtomicBool::new(false);

/// Arm one deterministic switch-phase pause on `cpu`. Production paths execute only a relaxed
/// load when no fixture has armed a pause.
#[allow(dead_code)]
pub fn arm_switch_pause(cpu: usize, stage: SwitchStage) {
    TEST_REACHED.store(false, Ordering::SeqCst);
    TEST_RELEASE.store(false, Ordering::SeqCst);
    TEST_CPU.store(u64::try_from(cpu).unwrap_or(u64::MAX), Ordering::SeqCst);
    TEST_STAGE.store(stage as u64, Ordering::SeqCst);
}

/// True when the armed switch phase was reached.
#[allow(dead_code)]
pub fn switch_pause_reached() -> bool {
    TEST_REACHED.load(Ordering::Acquire)
}

/// Release a switch suspended at its armed phase.
#[allow(dead_code)]
pub fn release_switch_pause() {
    TEST_RELEASE.store(true, Ordering::SeqCst);
}

/// Disarm every switch-phase pause.
#[allow(dead_code)]
pub fn disarm_switch_pause() {
    TEST_STAGE.store(0, Ordering::SeqCst);
    TEST_CPU.store(u64::MAX, Ordering::SeqCst);
    TEST_RELEASE.store(true, Ordering::SeqCst);
    TEST_REACHED.store(false, Ordering::SeqCst);
}

/// Deterministic switch-phase hook called from the production scheduler/architecture paths.
pub fn switch_pause(stage: SwitchStage, cpu: usize) {
    if TEST_STAGE.load(Ordering::Relaxed) != stage as u64 {
        return;
    }
    let armed_cpu = TEST_CPU.load(Ordering::Relaxed);
    if armed_cpu != u64::try_from(cpu).unwrap_or(u64::MAX) {
        return;
    }
    TEST_REACHED.store(true, Ordering::Release);
    while !TEST_RELEASE.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
}

/// Global kernel root lifetime state. Host tests use local `RootLifecycle` values.
#[allow(dead_code)]
pub static ROOT_LIFECYCLE: RootLifecycle = RootLifecycle::new();

#[cfg(test)]
#[path = "root_lifecycle_ut.rs"]
mod tests;
