// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Page-table root lifetime protocol shared by the schedulers and MMU switch paths.
//!
//! A root has three relevant lifetimes that must overlap safely:
//!
//! * an activation transition (`begin_activation` through `complete_activation`), during which
//!   both the outgoing root and the incoming root remain represented until the hardware switch
//!   and its required synchronization complete;
//! * an active current root installed on a CPU, including the scheduler handoff interval between
//!   selecting the next thread and completing the architectural switch; and
//! * a deferred operation lease (`lease_root`) that keeps a root incarnation alive while a
//!   completion or shootdown is pending.
//!
//! Retirement first publishes a fixed retiring marker, which rejects new activations and leases.
//! It then waits for in-progress switches to reach their architectural completion, and only then
//! checks whether any CPU still has the root current or any deferred lease still retains it. A
//! root with no published state (including one that was never active) has an independently
//! established inactive state under that marker. A root that remains referenced is quarantined
//! fail-stop: the marker is retained and its table frames are never returned to the allocator.
//!
//! The activation/retirement interlock uses sequentially consistent stores and loads:
//! `begin_activation` publishes the transition before checking the retiring marker, while
//! retirement publishes the marker before scanning transitions. An activation therefore either
//! observes the retirement or is observed by the retirement scan. No inter-thread synchronization
//! is supplied by the caller's address-space lock for scheduler switches.

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// Maximum CPUs tracked by the per-CPU root state.
pub const MAX_CPUS: usize = 64;
/// Maximum simultaneously retiring roots (bounded by the number of CPUs that can execute
/// destruction; overflow is a fail-stop quarantine).
pub const MAX_RETIRING_ROOTS: usize = 64;
/// Maximum distinct roots with outstanding deferred-operation leases.
pub const MAX_LEASE_SLOTS: usize = 256;

/// A root activation was refused. A refused activation must not change the hardware root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivationError {
    /// The incoming root has a live retirement marker.
    Retiring,
    /// A root switch is already in progress on this CPU.
    Busy,
    /// The CPU index is outside `MAX_CPUS`.
    InvalidCpu,
}

/// A root retirement marker could not be installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetirementError {
    /// The root was zero/invalid.
    InvalidRoot,
    /// The root already has a retirement marker.
    AlreadyRetiring,
    /// All fixed retirement slots are occupied (caller must retain/quarantine the root).
    Capacity,
}

struct CpuRootState {
    /// Root published for the CPU. During a switch this remains the outgoing root until
    /// `complete_activation` publishes the incoming root after architectural completion.
    current: AtomicU64,
    /// Incoming root of an in-progress switch, or the next root selected by the scheduler during
    /// the pre-switch handoff interval.
    incoming: AtomicU64,
    /// Hardware activation transition in progress (`begin_activation`..`complete_activation`).
    transitioning: AtomicBool,
    /// Scheduler committed to switching away from `current` (set before the terminal handoff and
    /// cleared only after the architectural switch completes).
    handoff: AtomicBool,
}

impl CpuRootState {
    const fn new() -> Self {
        Self {
            current: AtomicU64::new(0),
            incoming: AtomicU64::new(0),
            transitioning: AtomicBool::new(false),
            handoff: AtomicBool::new(false),
        }
    }
}

struct LeaseSlot {
    root: AtomicU64,
    refs: AtomicU64,
}

impl LeaseSlot {
    const fn new() -> Self {
        Self {
            root: AtomicU64::new(0),
            refs: AtomicU64::new(0),
        }
    }
}

/// The root lifetime state machine. A kernel static and host-test local instances use the same
/// implementation; instances are independent.
pub struct RootLifecycle {
    cpus: [CpuRootState; MAX_CPUS],
    retiring: [AtomicU64; MAX_RETIRING_ROOTS],
    retiring_count: AtomicUsize,
    lease_lock: AtomicBool,
    leases: [LeaseSlot; MAX_LEASE_SLOTS],
}

impl RootLifecycle {
    /// Construct an empty lifecycle state.
    pub const fn new() -> Self {
        Self {
            cpus: [const { CpuRootState::new() }; MAX_CPUS],
            retiring: [const { AtomicU64::new(0) }; MAX_RETIRING_ROOTS],
            retiring_count: AtomicUsize::new(0),
            lease_lock: AtomicBool::new(false),
            leases: [const { LeaseSlot::new() }; MAX_LEASE_SLOTS],
        }
    }

    fn align(root: u64) -> u64 {
        root & !0xfff
    }

    fn lock(&self) {
        while self
            .lease_lock
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    fn unlock(&self) {
        self.lease_lock.store(false, Ordering::Release);
    }

    /// Establish the initial current root of a CPU during boot before the scheduler publishes
    /// the first thread context. Later changes must use [`Self::begin_activation`].
    pub fn initialize_current(&self, cpu: usize, root: u64) {
        let Some(slot) = self.cpus.get(cpu) else {
            return;
        };
        let root = Self::align(root);
        if root == 0 {
            return;
        }
        let _ = slot
            .current
            .compare_exchange(0, root, Ordering::SeqCst, Ordering::SeqCst);
    }

    /// Mark the scheduler handoff interval before a CPU publishes a replacement and crosses the
    /// terminal handoff. `next_root` is retained so a concurrent retirement observes the
    /// intended incoming root even before `context::switch` enters `begin_activation`.
    pub fn begin_handoff(&self, cpu: usize, next_root: u64) {
        let Some(slot) = self.cpus.get(cpu) else {
            return;
        };
        slot.incoming
            .store(Self::align(next_root), Ordering::SeqCst);
        slot.handoff.store(true, Ordering::SeqCst);
    }

    /// Complete the scheduler handoff after the architectural root switch and its publication
    /// boundary have finished.
    pub fn end_handoff(&self, cpu: usize) {
        if let Some(slot) = self.cpus.get(cpu) {
            slot.handoff.store(false, Ordering::SeqCst);
            if !slot.transitioning.load(Ordering::SeqCst) {
                slot.incoming.store(0, Ordering::SeqCst);
            }
        }
    }

    /// Begin a hardware root transition to `new_root`.
    ///
    /// The transition remains represented until [`Self::complete_activation`] is called after
    /// the hardware switch and its required synchronization. If `new_root` is retiring the
    /// activation is rejected before any hardware change and no transition is left behind.
    pub fn begin_activation(
        &self,
        cpu: usize,
        new_root: u64,
    ) -> Result<Activation<'_>, ActivationError> {
        let Some(slot) = self.cpus.get(cpu) else {
            return Err(ActivationError::InvalidCpu);
        };
        let new_root = Self::align(new_root);
        let old_root = slot.current.load(Ordering::SeqCst);
        if slot.transitioning.load(Ordering::SeqCst) {
            return Err(ActivationError::Busy);
        }
        if new_root == old_root {
            if new_root != 0 && self.is_retiring(new_root) {
                return Err(ActivationError::Retiring);
            }
            return Ok(Activation {
                lifecycle: self,
                cpu,
                old_root,
                new_root,
                changed: false,
                completed: false,
            });
        }
        // A1: publish the transition before A2 checks the retiring markers. This is the
        // activation half of the SC interlock with retirement's marker-publication/scan sequence.
        slot.incoming.store(new_root, Ordering::SeqCst);
        slot.transitioning.store(true, Ordering::SeqCst);
        // A2: a retirement marker published before this check rejects the activation.
        if self.is_retiring(new_root) {
            slot.transitioning.store(false, Ordering::SeqCst);
            slot.incoming.store(0, Ordering::SeqCst);
            return Err(ActivationError::Retiring);
        }
        Ok(Activation {
            lifecycle: self,
            cpu,
            old_root,
            new_root,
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
            slot.current.store(activation.new_root, Ordering::SeqCst);
            slot.transitioning.store(false, Ordering::SeqCst);
            slot.incoming.store(0, Ordering::SeqCst);
        }
        activation.completed = true;
    }

    /// Current published root for `cpu`, or zero when not initialized.
    pub fn current_root(&self, cpu: usize) -> u64 {
        self.cpus
            .get(cpu)
            .map(|slot| slot.current.load(Ordering::SeqCst))
            .unwrap_or(0)
    }

    /// True when an in-progress switch or handoff on any CPU still names `root` as either its
    /// outgoing current root or its incoming root.
    pub fn switch_in_progress_references(&self, root: u64) -> bool {
        let root = Self::align(root);
        if root == 0 {
            return false;
        }
        let mut cpu = 0usize;
        while cpu < MAX_CPUS {
            if let Some(slot) = self.cpus.get(cpu)
                && (slot.transitioning.load(Ordering::SeqCst)
                    || slot.handoff.load(Ordering::SeqCst))
                && (slot.current.load(Ordering::SeqCst) == root
                    || slot.incoming.load(Ordering::SeqCst) == root)
            {
                return true;
            }
            cpu = cpu.saturating_add(1);
        }
        false
    }

    /// Wait until every in-progress activation or scheduler handoff naming `root` has reached its
    /// architectural completion. A silent CPU that is merely current (without a switch in
    /// progress) is not waited for; destruction observes it as referenced and quarantines instead.
    pub fn wait_for_switch_departure(&self, root: u64) {
        let root = Self::align(root);
        if root == 0 {
            return;
        }
        while self.switch_in_progress_references(root) {
            core::hint::spin_loop();
        }
    }

    /// Compatibility query: true when an in-progress switch or handoff references `root`.
    #[allow(dead_code)]
    pub fn transition_references(&self, root: u64) -> bool {
        self.switch_in_progress_references(root)
    }

    /// True when any CPU currently publishes `root` or an in-progress transition/handoff names
    /// it as the incoming root.
    pub fn root_referenced(&self, root: u64) -> bool {
        let root = Self::align(root);
        if root == 0 {
            return false;
        }
        let mut cpu = 0usize;
        while cpu < MAX_CPUS {
            if let Some(slot) = self.cpus.get(cpu) {
                let switching = slot.transitioning.load(Ordering::SeqCst)
                    || slot.handoff.load(Ordering::SeqCst);
                if slot.current.load(Ordering::SeqCst) == root {
                    return true;
                }
                if switching && slot.incoming.load(Ordering::SeqCst) == root {
                    return true;
                }
            }
            cpu = cpu.saturating_add(1);
        }
        false
    }

    /// Explicit inactive-state proof used after switch departure: no current/referenced root,
    /// no in-progress switch, and no deferred lease retains the incarnation.
    pub fn root_inactive(&self, root: u64) -> bool {
        let root = Self::align(root);
        if root == 0 {
            return false;
        }
        !self.switch_in_progress_references(root)
            && !self.root_referenced(root)
            && !self.has_leases(root)
    }

    /// True when `cpu` currently publishes `root` or is transitioning to/from it.
    #[allow(dead_code)]
    pub fn cpu_references_root(&self, cpu: usize, root: u64) -> bool {
        let root = Self::align(root);
        if root == 0 {
            return false;
        }
        let Some(slot) = self.cpus.get(cpu) else {
            return false;
        };
        let switching =
            slot.transitioning.load(Ordering::SeqCst) || slot.handoff.load(Ordering::SeqCst);
        slot.current.load(Ordering::SeqCst) == root
            || (switching && slot.incoming.load(Ordering::SeqCst) == root)
    }

    /// True when a retirement marker exists for `root`.
    pub fn is_retiring(&self, root: u64) -> bool {
        let root = Self::align(root);
        if root == 0 {
            return false;
        }
        if self.retiring_count.load(Ordering::SeqCst) == 0 {
            return false;
        }
        let mut index = 0usize;
        while index < MAX_RETIRING_ROOTS {
            if self
                .retiring
                .get(index)
                .is_some_and(|slot| slot.load(Ordering::SeqCst) == root)
            {
                return true;
            }
            index = index.saturating_add(1);
        }
        false
    }

    /// Publish a retirement marker for `root`. The marker rejects new activations/leases and
    /// must remain occupied until the caller has established that no transition, lease or
    /// current CPU references the root and has released its page-table frames. Keeping the
    /// returned value without calling `finish_retirement` intentionally retains the marker.
    pub fn begin_retirement(&self, root: u64) -> Result<Retirement<'_>, RetirementError> {
        let root = Self::align(root);
        if root == 0 {
            return Err(RetirementError::InvalidRoot);
        }
        self.lock();
        if self.is_retiring(root) {
            self.unlock();
            return Err(RetirementError::AlreadyRetiring);
        }
        let mut index = 0usize;
        let mut chosen = None;
        while index < MAX_RETIRING_ROOTS {
            if self
                .retiring
                .get(index)
                .is_some_and(|slot| slot.load(Ordering::SeqCst) == 0)
            {
                chosen = Some(index);
                break;
            }
            index = index.saturating_add(1);
        }
        let Some(index) = chosen else {
            self.unlock();
            return Err(RetirementError::Capacity);
        };
        // Increment before publication so the fast-path count can never hide a marker; marker
        // publication remains the interlock point against a concurrent activation check.
        self.retiring_count.fetch_add(1, Ordering::SeqCst);
        if let Some(slot) = self.retiring.get(index) {
            slot.store(root, Ordering::SeqCst);
        }
        self.unlock();
        Ok(Retirement {
            _lifecycle: self,
            slot: index,
            root,
        })
    }

    /// Clear a retirement marker after all references have drained and the root frames have been
    /// released. Quarantined roots deliberately do not call this, so their marker remains a
    /// permanent activation exclusion until reboot.
    pub fn finish_retirement(&self, retirement: Retirement<'_>) {
        self.lock();
        if let Some(slot) = self.retiring.get(retirement.slot)
            && slot.load(Ordering::SeqCst) == retirement.root
        {
            slot.store(0, Ordering::SeqCst);
            self.retiring_count.fetch_sub(1, Ordering::SeqCst);
        }
        self.unlock();
    }

    /// Retain a lease on `root` while a deferred operation uses its root identity. Returns
    /// `None` when a retiring root rejects the lease or the bounded lease table is full.
    pub fn lease_root<'a>(&'a self, root: u64) -> Option<RootLease<'a>> {
        let root = Self::align(root);
        if root == 0 {
            return None;
        }
        self.lock();
        if self.is_retiring(root) {
            self.unlock();
            return None;
        }
        let mut chosen = None;
        let mut index = 0usize;
        while index < MAX_LEASE_SLOTS {
            if let Some(slot) = self.leases.get(index) {
                if slot.root.load(Ordering::SeqCst) == root {
                    slot.refs.fetch_add(1, Ordering::SeqCst);
                    chosen = Some(index);
                    break;
                }
                if slot.root.load(Ordering::SeqCst) == 0 && slot.refs.load(Ordering::SeqCst) == 0 {
                    slot.root.store(root, Ordering::SeqCst);
                    slot.refs.store(1, Ordering::SeqCst);
                    chosen = Some(index);
                    break;
                }
            }
            index = index.saturating_add(1);
        }
        self.unlock();
        chosen.map(|slot| RootLease {
            lifecycle: self,
            slot,
            root,
        })
    }

    fn release_lease(&self, slot: usize, root: u64) {
        self.lock();
        if let Some(entry) = self.leases.get(slot)
            && entry.root.load(Ordering::SeqCst) == root
        {
            let old = entry.refs.load(Ordering::SeqCst);
            if old <= 1 {
                entry.refs.store(0, Ordering::SeqCst);
                entry.root.store(0, Ordering::SeqCst);
            } else {
                entry.refs.store(old.saturating_sub(1), Ordering::SeqCst);
            }
        }
        self.unlock();
    }

    /// True while any deferred-operation lease retains `root`.
    pub fn has_leases(&self, root: u64) -> bool {
        let root = Self::align(root);
        if root == 0 {
            return false;
        }
        self.lock();
        let mut held = false;
        let mut index = 0usize;
        while index < MAX_LEASE_SLOTS {
            if let Some(slot) = self.leases.get(index)
                && slot.root.load(Ordering::SeqCst) == root
                && slot.refs.load(Ordering::SeqCst) != 0
            {
                held = true;
                break;
            }
            index = index.saturating_add(1);
        }
        self.unlock();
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
            slot.transitioning.store(false, Ordering::SeqCst);
            slot.incoming.store(0, Ordering::SeqCst);
        }
    }
}

/// A live retirement marker. It deliberately has no clearing `Drop`: abandoning it retains the
/// marker and keeps the root unavailable for activation (fail-stop ownership).
pub struct Retirement<'a> {
    _lifecycle: &'a RootLifecycle,
    slot: usize,
    root: u64,
}

#[allow(dead_code)]
impl Retirement<'_> {
    /// Root retained by this marker.
    pub fn root(&self) -> u64 {
        self.root
    }
}

/// A deferred-operation lease keeping a root identity alive until dropped.
pub struct RootLease<'a> {
    lifecycle: &'a RootLifecycle,
    slot: usize,
    root: u64,
}

#[allow(dead_code)]
impl RootLease<'_> {
    /// Root kept alive by this lease.
    pub fn root(&self) -> u64 {
        self.root
    }
}

impl Drop for RootLease<'_> {
    fn drop(&mut self) {
        self.lifecycle.release_lease(self.slot, self.root);
    }
}

/// Global kernel root lifetime state. Host tests use local `RootLifecycle` values.
#[allow(dead_code)]
pub static ROOT_LIFECYCLE: RootLifecycle = RootLifecycle::new();

#[cfg(test)]
#[path = "root_lifecycle_ut.rs"]
mod tests;
