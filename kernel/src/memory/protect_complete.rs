// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Completion policy for deferred TLB work and address-space identity.
//!
//! `unmap` and `protect` change the page tables under the address-space mutex and issue the
//! cross-CPU invalidation after the mutex is dropped. This module holds the pure decisions that
//! both architecture paths apply, so the failure policy can be tested on the host:
//!
//! * [`TlbWait`] bounds the acknowledgement wait. A target that never answers must produce a
//!   terminal failure after the release deadline; the wait is never unbounded.
//! * [`FrameDisposition`] says what happens to the frames of a removed range. An unconfirmed
//!   revocation never returns them to the allocator; they are quarantined and accounted instead.
//! * [`targets_cpu`] selects the CPUs that can still hold a translation of the changed root.
//! * [`RetirementState`] binds one table removal to its [`RetirementRequest`] and accepts only
//!   a matching, fresh opaque [`TlbCompletion`] receipt; no Boolean value can directly authorize
//!   table-frame release.
//! * [`AsidTable`] gives each address-space root a generation-owned ASID, retains the ASIDs of
//!   CPUs that are still running the root across a rollover, and reclaims the rest only after the
//!   rollover invalidation (OpenBSD `sys/arch/arm64/arm64/pmap.c` `pmap_find_asid`,
//!   `pmap_rollover_asid`, `pmap_allocate_asid`, `pmap_free_asid`; ISC, mechanics only, no paired
//!   ASIDs and no random search).
//!
//! The aarch64 and x86-64 code in `sched`, `smp` and `memory::uspace` calls these decisions; the
//! host tests in `protect_complete_ut.rs` compile this module directly.

// The x86-64 build compiles the shared contract but has no ASID field, so the aarch64 half is
// unreferenced there; the aarch64 kernel and the host tests use it.
#![cfg_attr(target_arch = "x86_64", allow(dead_code))]

use core::sync::atomic::{AtomicU64, Ordering};

use raven_abi::errno::Errno;

/// Number of architectural ASIDs in the 8-bit `TTBR0_EL1.ASID` field.
pub const ASID_COUNT: usize = 256;

/// Monotonic receipt sequence shared by all table-retirement completions.
static NEXT_COMPLETION_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Current completion-sequence watermark.
///
/// A retirement request captures this before its removal is completed; a receipt minted before
/// that point is rejected as stale even if it names the same root and range.
pub fn current_completion_sequence() -> u64 {
    NEXT_COMPLETION_SEQUENCE.load(Ordering::Acquire)
}

fn allocate_completion_sequence() -> u64 {
    NEXT_COMPLETION_SEQUENCE
        .fetch_add(1, Ordering::AcqRel)
        .saturating_add(1)
}

/// Identity of one root incarnation at the time its tables were removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootIdentity {
    root: u64,
    incarnation: u64,
}

impl RootIdentity {
    /// Bind a physical root to its registered incarnation token.
    pub const fn new(root: u64, incarnation: u64) -> Self {
        Self { root, incarnation }
    }

    /// Physical root address.
    #[allow(dead_code)] // accessor used by host authority tests and future diagnostics
    pub const fn root(self) -> u64 {
        self.root
    }

    /// Registered incarnation token.
    #[allow(dead_code)] // accessor used by host authority tests and future diagnostics
    pub const fn incarnation(self) -> u64 {
        self.incarnation
    }
}

/// Scope covered by a removal whose table frames are pending completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetirementScope {
    /// A removed virtual range. A zero-length range is never a valid completion.
    Range {
        /// First removed virtual address.
        start: u64,
        /// Removed length in bytes.
        len: u64,
    },
    /// A whole address-space root retired after the root quiescence protocol.
    WholeRoot,
}

impl RetirementScope {
    /// A removed virtual range.
    pub const fn range(start: u64, len: u64) -> Self {
        Self::Range { start, len }
    }

    /// An explicit whole-root retirement.
    #[allow(dead_code)] // accessor used by host authority tests and future diagnostics
    pub const fn whole_root() -> Self {
        Self::WholeRoot
    }
}

/// Binding of a removal operation to the completion that may resolve it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetirementRequest {
    identity: RootIdentity,
    scope: RetirementScope,
    operation: u64,
    after_sequence: u64,
}

impl RetirementRequest {
    /// Create the binding for one removal operation.
    pub const fn new(
        identity: RootIdentity,
        scope: RetirementScope,
        operation: u64,
        after_sequence: u64,
    ) -> Self {
        Self {
            identity,
            scope,
            operation,
            after_sequence,
        }
    }

    /// Root/incarnation identity.
    #[allow(dead_code)] // accessor used by host authority tests and future diagnostics
    pub const fn identity(self) -> RootIdentity {
        self.identity
    }

    /// Physical root address.
    pub const fn root(self) -> u64 {
        self.identity.root
    }

    /// Registered incarnation token.
    #[allow(dead_code)] // accessor used by host authority tests and future diagnostics
    pub const fn incarnation(self) -> u64 {
        self.identity.incarnation
    }

    /// Covered scope.
    pub const fn scope(self) -> RetirementScope {
        self.scope
    }

    /// Removing-operation identity.
    #[allow(dead_code)] // accessor used by host authority tests and future diagnostics
    pub const fn operation(self) -> u64 {
        self.operation
    }

    /// Completion-sequence watermark at removal binding.
    #[allow(dead_code)] // accessor used by host authority tests and future diagnostics
    pub const fn after_sequence(self) -> u64 {
        self.after_sequence
    }

    /// Removed virtual range when the scope is a range.
    #[allow(dead_code)] // accessor used by host authority tests and future diagnostics
    pub const fn range(self) -> Option<(u64, u64)> {
        match self.scope {
            RetirementScope::Range { start, len } => Some((start, len)),
            RetirementScope::WholeRoot => None,
        }
    }
}

/// Opaque receipt for one architectural completion attempt.
///
/// Receipts are minted only by the architecture completion paths or the whole-root retirement
/// protocol; constructing one requires carrying the exact `RetirementRequest` that was flushed.
/// The contained Boolean is the low-level hardware result and is not sufficient by itself to
/// release any frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TlbCompletion {
    request: RetirementRequest,
    sequence: u64,
    completed: bool,
}

impl TlbCompletion {
    /// Mint a receipt from an architectural range flush.
    pub(crate) fn from_flush(request: RetirementRequest, completed: bool) -> Self {
        Self {
            request,
            sequence: allocate_completion_sequence(),
            completed,
        }
    }

    /// Mint the receipt for a completed whole-root quiescence and retirement proof.
    pub(crate) fn from_whole_root_retirement(request: RetirementRequest) -> Self {
        Self {
            request,
            sequence: allocate_completion_sequence(),
            completed: true,
        }
    }

    /// The exact request this receipt covers.
    #[allow(dead_code)] // accessor used by host authority tests and future diagnostics
    pub const fn request(self) -> RetirementRequest {
        self.request
    }

    /// Monotonic receipt sequence.
    #[allow(dead_code)] // accessor used by host authority tests and future diagnostics
    pub const fn sequence(self) -> u64 {
        self.sequence
    }

    /// Low-level hardware completion result.
    pub const fn is_complete(self) -> bool {
        self.completed
    }
}

/// Why a completion receipt cannot resolve a pending table retirement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionError {
    /// The pending retirement was already resolved, released or abandoned.
    AlreadyResolved,
    /// The receipt names a different physical root.
    WrongRoot,
    /// The receipt belongs to a different root incarnation generation.
    WrongGeneration,
    /// The receipt was minted before this removal was bound.
    StaleCompletion,
    /// The receipt belongs to a different removal operation.
    WrongOperation,
    /// The receipt covers a different range or root scope.
    WrongScope,
    /// A range completion carried zero length.
    EmptyRange,
}

/// Pure authorization state for one pending table retirement.
///
/// The state is resolved exactly once, only by a receipt that matches the bound root,
/// incarnation, operation, scope and freshness. A matching failed hardware result resolves to
/// quarantine; no Boolean shortcut can produce a release disposition.
#[derive(Clone, Copy, Debug)]
pub struct RetirementState {
    request: RetirementRequest,
    nonempty: bool,
    resolved: bool,
}

impl RetirementState {
    /// Bind a pending retirement to its request.
    pub const fn new(request: RetirementRequest, nonempty: bool) -> Self {
        Self {
            request,
            nonempty,
            resolved: false,
        }
    }

    /// The bound request.
    pub const fn request(&self) -> RetirementRequest {
        self.request
    }

    /// True once a valid receipt or abandonment resolved the state.
    pub const fn is_resolved(&self) -> bool {
        self.resolved
    }

    /// Resolve the pending retirement with an architectural receipt.
    ///
    /// A rejected receipt leaves the state pending. A matching receipt resolves once: success
    /// yields release, failure yields quarantine.
    pub fn complete(
        &mut self,
        completion: TlbCompletion,
    ) -> Result<FrameDisposition, CompletionError> {
        if self.resolved {
            return Err(CompletionError::AlreadyResolved);
        }
        self.validate(completion)?;
        self.resolved = true;
        Ok(if completion.completed {
            FrameDisposition::Release
        } else {
            FrameDisposition::Quarantine
        })
    }

    fn validate(&self, completion: TlbCompletion) -> Result<(), CompletionError> {
        let request = self.request;
        let receipt = completion.request;
        if receipt.identity.root != request.identity.root {
            return Err(CompletionError::WrongRoot);
        }
        if receipt.identity.incarnation != request.identity.incarnation {
            return Err(CompletionError::WrongGeneration);
        }
        if receipt.operation != request.operation {
            return Err(CompletionError::WrongOperation);
        }
        if completion.sequence <= request.after_sequence {
            return Err(CompletionError::StaleCompletion);
        }
        if let RetirementScope::Range { len: 0, .. } = receipt.scope {
            return Err(CompletionError::EmptyRange);
        }
        if self.nonempty && matches!(request.scope, RetirementScope::Range { len: 0, .. }) {
            return Err(CompletionError::EmptyRange);
        }
        if receipt.scope != request.scope {
            return Err(CompletionError::WrongScope);
        }
        Ok(())
    }

    /// Resolve a pending retirement without completion, accounting it for quarantine.
    pub fn abandon(&mut self) -> Option<FrameDisposition> {
        if self.resolved {
            None
        } else {
            self.resolved = true;
            Some(FrameDisposition::Quarantine)
        }
    }
}

/// A bounded cross-CPU invalidation wait.
///
/// `start` is the monotonic time the request was published, `diagnostic_ns` is the delay after
/// which a still-silent target is reported, and `hold_ns` is the release bound after which the
/// caller stops waiting and reports an unconfirmed completion.
#[derive(Clone, Copy, Debug)]
pub struct TlbWait {
    start: u64,
    diagnostic_ns: u64,
    release_ns: u64,
}

impl TlbWait {
    /// Start a wait at `start`.
    pub const fn new(start: u64, diagnostic_ns: u64, release_ns: u64) -> Self {
        Self {
            start,
            diagnostic_ns,
            release_ns,
        }
    }

    /// Whether the diagnostic deadline has passed.
    pub fn past_diagnostic(&self, now: u64) -> bool {
        now.saturating_sub(self.start) >= self.diagnostic_ns
    }

    /// Whether the release bound has passed and the wait must fail terminally.
    pub fn released(&self, now: u64) -> bool {
        now.saturating_sub(self.start) >= self.release_ns
    }
}

/// The public result of a `protect` whose shootdown completion is `completed`.
///
/// `EAGAIN` is the retryable failure: the protection change is already applied locally, but the
/// caller is told the cross-CPU invalidation is unconfirmed so it never treats the mapping as
/// fully protected. Repeating `protect` reapplies the same protection and publishes a new flush.
pub fn protect_result(completed: bool) -> Result<(), Errno> {
    if completed {
        Ok(())
    } else {
        Err(Errno::EAGAIN)
    }
}

/// What may happen to the frames of a removed range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameDisposition {
    /// The invalidation completed; the frames may be returned to the allocator.
    Release,
    /// The invalidation is unconfirmed; the frames must not be reused.
    Quarantine,
}

/// The frames of a removed range may be released only after a confirmed invalidation.
///
/// This is the disposition for both data frames and detached page-table frames collected by the
/// same unmap transaction.
#[allow(dead_code)] // retained public policy helper; table release uses RetirementState
pub fn unmap_disposition(completed: bool) -> FrameDisposition {
    if completed {
        FrameDisposition::Release
    } else {
        FrameDisposition::Quarantine
    }
}

/// An address-space root may be unwound only after the quiescence proof established that no
/// online CPU still publishes or runs it. A still-referenced root is retained (fail-stop).
pub fn root_retirement_disposition(referenced: bool) -> FrameDisposition {
    if referenced {
        FrameDisposition::Quarantine
    } else {
        FrameDisposition::Release
    }
}

/// The public result of a `unmap` whose shootdown completion is `completed`.
///
/// `EAGAIN` is retryable and means the mapping is gone but the cross-CPU revocation is
/// unconfirmed, matching the `protect` completion contract.
pub fn unmap_result(completed: bool) -> Result<(), Errno> {
    if completed {
        Ok(())
    } else {
        Err(Errno::EAGAIN)
    }
}

/// Whether a remote CPU must receive the invalidation.
///
/// When `known_root` is false the caller does not know which address space the range belongs to
/// and every other online CPU is targeted. Otherwise only a CPU whose published root equals the
/// changed `root` can hold a translation of it (FreeBSD `mp_machdep.c`
/// `smp_targeted_tlb_shootdown_native` copies `pmap_invalidate_cpu_mask(pmap)`).
pub fn targets_cpu(known_root: bool, root: u64, cpu_root: u64, is_self: bool) -> bool {
    if is_self {
        return false;
    }
    !known_root || root == cpu_root
}

/// A generation-owned ASID assignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AsidLease {
    /// The 8-bit ASID written into `TTBR0_EL1`.
    pub asid: u8,
    /// The allocator generation that owns the ASID.
    pub generation: u64,
}

/// The result of asking for an ASID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AsidAssignment {
    /// The lease for the root.
    pub lease: AsidLease,
    /// True when the allocator rolled over; the caller must invalidate every TLB entry before it
    /// installs the new lease.
    pub rolled: bool,
}

/// Per-root ASID ownership table.
///
/// `used` is the allocation bitmap, `roots` names the address-space root that owns each ASID in
/// the current generation, and `next` round-robins the search so a just-freed ASID is not handed
/// back immediately. The table is not self-synchronising; the caller holds one lock around
/// [`AsidTable::assign`] and the TLB invalidation a rollover requires.
#[derive(Clone)]
pub struct AsidTable {
    used: [u64; ASID_COUNT / 64],
    roots: [u64; ASID_COUNT],
    generation: u64,
    next: u8,
}

impl AsidTable {
    /// An empty table. ASID 0 is reserved for the kernel's empty user root.
    pub const fn new() -> Self {
        let mut used = [0u64; ASID_COUNT / 64];
        used[0] = 1;
        Self {
            used,
            roots: [0; ASID_COUNT],
            generation: 1,
            next: 1,
        }
    }

    /// The ASID for `root`, allocating or rolling over as needed.
    ///
    /// `active` lists the ASIDs currently installed on online CPUs. A rollover retains exactly
    /// those ASIDs in the new generation and reclaims every other ASID after the invalidation
    /// the caller performs for `rolled == true`.
    pub fn assign(&mut self, root: u64, active: &[u8]) -> AsidAssignment {
        if root == 0 {
            return AsidAssignment {
                lease: AsidLease {
                    asid: 0,
                    generation: self.generation,
                },
                rolled: false,
            };
        }
        let mut asid = 0usize;
        while asid < ASID_COUNT {
            if self.is_used(asid) && self.root_of(asid) == root {
                return AsidAssignment {
                    lease: AsidLease {
                        asid: asid as u8,
                        generation: self.generation,
                    },
                    rolled: false,
                };
            }
            asid = asid.saturating_add(1);
        }
        if let Some(free) = self.find_free() {
            return AsidAssignment {
                lease: self.take_free(free, root),
                rolled: false,
            };
        }
        self.rollover(active);
        let free = self.find_free().unwrap_or(1);
        AsidAssignment {
            lease: self.take_free(free, root),
            rolled: true,
        }
    }

    /// Start a new generation, retaining the ASIDs of CPUs that still run their root.
    ///
    /// Every other ASID is free again only after the caller broadcasts the TLB invalidation that
    /// `rolled == true` requires: the hardware may still hold an entry for it at a CPU that is
    /// not currently running the root.
    fn rollover(&mut self, active: &[u8]) {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.used = [0; ASID_COUNT / 64];
        self.set_used(0, true);
        for asid in active {
            let value = usize::from(*asid);
            if value != 0 && value < ASID_COUNT && self.root_of(value) != 0 {
                self.set_used(value, true);
            }
        }
        self.next = 1;
    }

    fn root_of(&self, asid: usize) -> u64 {
        self.roots.get(asid).copied().unwrap_or(0)
    }

    fn is_used(&self, asid: usize) -> bool {
        let bit = asid % 64;
        self.used
            .get(asid / 64)
            .is_some_and(|word| word & (1u64 << bit) != 0)
    }

    fn set_used(&mut self, asid: usize, used: bool) {
        let bit = asid % 64;
        let mask = 1u64 << bit;
        if let Some(word) = self.used.get_mut(asid / 64) {
            if used {
                *word |= mask;
            } else {
                *word &= !mask;
            }
        }
    }

    fn find_free(&self) -> Option<usize> {
        let start = usize::from(self.next).min(ASID_COUNT.saturating_sub(1));
        let mut step = 0usize;
        while step < ASID_COUNT {
            let asid = start.saturating_add(step) % ASID_COUNT;
            if !self.is_used(asid) {
                return Some(asid);
            }
            step = step.saturating_add(1);
        }
        None
    }

    fn take_free(&mut self, asid: usize, root: u64) -> AsidLease {
        self.set_used(asid, true);
        if let Some(slot) = self.roots.get_mut(asid) {
            *slot = root;
        }
        self.next = (asid.saturating_add(1) % ASID_COUNT) as u8;
        AsidLease {
            asid: asid as u8,
            generation: self.generation,
        }
    }

    /// Return the lease currently owned by `root`, without allocating a new one.
    pub fn lease_of(&self, root: u64) -> Option<AsidLease> {
        if root == 0 {
            return None;
        }
        let mut asid = 0usize;
        while asid < ASID_COUNT {
            if asid != 0 && self.is_used(asid) && self.root_of(asid) == root {
                return Some(AsidLease {
                    asid: asid as u8,
                    generation: self.generation,
                });
            }
            asid = asid.saturating_add(1);
        }
        None
    }

    /// Remove `root`'s lease before its physical root frame can be reused.
    ///
    /// A recycled root PA must not inherit the old ownership: without this retirement
    /// `assign(root, ...)` would return the previous ASID before rollover and could reuse a
    /// translation context from the destroyed address space. The caller holds the ASID
    /// assignment interlock and must complete translation invalidation before returning the
    /// root frame to the allocator or allowing a new installation with the old ASID.
    pub fn retire_root(&mut self, root: u64) -> Option<AsidLease> {
        let lease = self.lease_of(root)?;
        let asid = usize::from(lease.asid);
        self.set_used(asid, false);
        if let Some(slot) = self.roots.get_mut(asid) {
            *slot = 0;
        }
        Some(lease)
    }

    /// Retire `root` and require a completed invalidation callback before returning.
    ///
    /// The callback runs while the table is still exclusively borrowed, so the caller's
    /// assignment/rollover interlock remains held across lease retirement and the architectural
    /// invalidation completion. The callback receives the retired lease so tests can verify the
    /// retirement happened before the completion point; every destruction runs the callback,
    /// including a never-installed root with no lease (`None`), because the conservative policy
    /// must not leave an old root's cached dependency unretired.
    pub fn retire_root_with_invalidation(
        &mut self,
        root: u64,
        invalidate: impl FnOnce(Option<AsidLease>),
    ) -> Option<AsidLease> {
        let lease = self.retire_root(root);
        invalidate(lease);
        lease
    }
}

impl Default for AsidTable {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "protect_complete_ut.rs"]
mod tests;
