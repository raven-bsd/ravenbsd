// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! User address spaces.
//!
//! x86-64 copies PML4 entries 256..512 from the kernel root, so all kernel mappings are shared.
//! aarch64 keeps the kernel in TTBR1 and allocates a zeroed TTBR0 root: the two roots are
//! separate registers, so the user root only ever contains user entries. Dropping an address
//! space frees only its user-half page-table frames; mapped data frames belong to the
//! address-space owner and are not touched.

#![allow(dead_code)] // S08/S24 construct and use address spaces.

use raven_rmm::{
    DetachedTables, FreshMap, MapError, PageFlags, PageSize, PhysAddr, UnmapRange, VirtAddr,
};

use crate::memory::frame;
#[cfg(target_arch = "x86_64")]
use crate::memory::paging;
use crate::memory::paging::{KernelMapperBackend, OwnerKernelMapper};
use crate::memory::root_lifecycle::{ROOT_LIFECYCLE, Retirement, RootIncarnation, RootLease};
use crate::memory::table_retire::{self, PendingTableRetirement};

/// Owner-issued authority required to construct an identity-bound raw address-space mapper and
/// its private kernel backend. The field is private to this module, so sibling modules cannot
/// synthesize the capability or use `paging` helpers with an invented root identity.
pub(crate) struct OwnerMapperCapability {
    _private: (),
}

impl OwnerMapperCapability {
    const fn new() -> Self {
        Self { _private: () }
    }
}

/// A mapper over an address-space root that cannot perform unguarded table pruning.
///
/// Only the bound [`RemovalOwner`] obtains the underlying mapper and its private detached
/// collection; ordinary mapping/protection code sees this wrapper's safe surface.
pub struct AddressSpaceMapper<'a> {
    inner: OwnerKernelMapper<'a>,
}

impl<'a> AddressSpaceMapper<'a> {
    /// Map one page.
    pub fn map(
        &mut self,
        virt: VirtAddr,
        phys: PhysAddr,
        flags: PageFlags,
        size: PageSize,
    ) -> Result<(), MapError> {
        self.inner.map(virt, phys, flags, size)
    }

    /// Publish a leaf with user-traversable ancestors, independently of the leaf privilege.
    pub fn map_with_user_tables(
        &mut self,
        virt: VirtAddr,
        phys: PhysAddr,
        flags: PageFlags,
        size: PageSize,
    ) -> Result<(), MapError> {
        self.inner.map_with_user_tables(virt, phys, flags, size)
    }

    /// Unmap one leaf without detaching empty intermediate tables.
    pub fn unmap(&mut self, virt: VirtAddr) -> Result<PhysAddr, MapError> {
        self.inner.unmap(virt)
    }

    /// Translate a virtual address, distinguishing unreadable from absent mappings.
    pub fn translate_checked(
        &mut self,
        virt: VirtAddr,
    ) -> Result<Option<(PhysAddr, PageFlags, PageSize)>, MapError> {
        self.inner.translate_checked(virt)
    }

    /// Translate a virtual address.
    pub fn translate(&mut self, virt: VirtAddr) -> Option<(PhysAddr, PageFlags, PageSize)> {
        self.inner.translate(virt)
    }

    /// Count mapped base pages in a range.
    pub fn count_mapped_pages(&self, start: VirtAddr, len: u64) -> u64 {
        self.inner.count_mapped_pages(start, len)
    }

    /// Change leaf protections.
    pub fn protect(&mut self, virt: VirtAddr, flags: PageFlags) -> Result<(), MapError> {
        self.inner.protect(virt, flags)
    }

    /// Map a contiguous range with mixed page sizes.
    pub fn map_range(
        &mut self,
        virt: VirtAddr,
        phys: PhysAddr,
        len: u64,
        flags: PageFlags,
    ) -> Result<(), MapError> {
        self.inner.map_range(virt, phys, len, flags)
    }

    /// Map a fresh contiguous range.
    pub fn map_fresh_range(
        &mut self,
        virt: VirtAddr,
        phys: PhysAddr,
        len: u64,
        flags: PageFlags,
    ) -> Result<u64, MapError> {
        self.inner.map_fresh_range(virt, phys, len, flags)
    }

    /// Map fresh non-contiguous pages.
    pub fn map_fresh_pages(
        &mut self,
        virt: VirtAddr,
        frames: &[PhysAddr],
        flags: PageFlags,
    ) -> Result<u64, MapError> {
        self.inner.map_fresh_pages(virt, frames, flags)
    }

    /// Map fresh non-contiguous pages and report exact per-frame rollback outcomes.
    pub fn map_fresh_pages_recorded(
        &mut self,
        virt: VirtAddr,
        frames: &[PhysAddr],
        flags: PageFlags,
        outcomes: &mut [raven_rmm::FreshFrameOutcome],
    ) -> Result<u64, MapError> {
        self.inner
            .map_fresh_pages_recorded(virt, frames, flags, outcomes)
    }

    /// Map fresh pages and report their publication counts.
    pub fn map_fresh_pages_counted(
        &mut self,
        virt: VirtAddr,
        frames: &[PhysAddr],
        flags: PageFlags,
    ) -> Result<FreshMap, MapError> {
        self.inner.map_fresh_pages_counted(virt, frames, flags)
    }

    /// Map fresh pages, publication counts and exact per-frame rollback outcomes.
    pub fn map_fresh_pages_counted_recorded(
        &mut self,
        virt: VirtAddr,
        frames: &[PhysAddr],
        flags: PageFlags,
        outcomes: &mut [raven_rmm::FreshFrameOutcome],
    ) -> Result<FreshMap, MapError> {
        self.inner
            .map_fresh_pages_counted_recorded(virt, frames, flags, outcomes)
    }

    /// Allocate a new address-space root copying another root's upper half.
    pub(crate) fn new_address_space(
        &mut self,
        copy_kernel_half_from: PhysAddr,
    ) -> Result<raven_rmm::NewAddressSpace<crate::memory::frame::TableToken>, MapError> {
        self.inner.new_address_space(copy_kernel_half_from)
    }
}

/// A user address space root.
pub struct AddressSpace {
    root: PhysAddr,
    incarnation: RootIncarnation,
    backend: KernelMapperBackend,
}

impl AddressSpace {
    /// Create a new empty address space.
    #[cfg(target_arch = "x86_64")]
    pub fn new() -> Result<Self, MapError> {
        let source = paging::kernel_root().ok_or(MapError::OutOfFrames)?;
        let new_space = paging::with_kernel_mapper(|mapper| mapper.new_address_space(source))??;
        let (root, token) = new_space.into_parts();
        let incarnation = match ROOT_LIFECYCLE.register_root(root.0) {
            Ok(incarnation) => incarnation,
            Err(_) => {
                if let Err((error, _token)) = crate::memory::frame::free_unlinked_table_frame(
                    crate::memory::frame::PhysAddr(root.0),
                    token,
                ) {
                    let _ = table_retire::quarantine_failed_unlinked(root, error);
                }
                return Err(MapError::OutOfFrames);
            }
        };
        if !crate::memory::frame::mark_table_live(crate::memory::frame::PhysAddr(root.0), token) {
            let _ = ROOT_LIFECYCLE
                .begin_retirement(root.0, incarnation)
                .map(|retirement| ROOT_LIFECYCLE.finish_retirement(retirement));
            let _ = table_retire::quarantine_exceptional_table(root);
            return Err(MapError::OutOfFrames);
        }
        Ok(Self {
            root,
            incarnation,
            backend: KernelMapperBackend::new(&OwnerMapperCapability::new()),
        })
    }

    /// Create a new empty address space with its own zeroed TTBR0 root.
    #[cfg(target_arch = "aarch64")]
    pub fn new() -> Result<Self, MapError> {
        let (root, token) =
            crate::memory::frame::alloc_zeroed_table_frame().ok_or(MapError::OutOfFrames)?;
        let incarnation = match ROOT_LIFECYCLE.register_root(root.0) {
            Ok(incarnation) => incarnation,
            Err(_) => {
                if let Err((error, _token)) =
                    crate::memory::frame::free_unlinked_table_frame(root, token)
                {
                    let _ = table_retire::quarantine_failed_unlinked(PhysAddr(root.0), error);
                }
                return Err(MapError::OutOfFrames);
            }
        };
        if !crate::memory::frame::mark_table_live(root, token) {
            let _ = ROOT_LIFECYCLE
                .begin_retirement(root.0, incarnation)
                .map(|retirement| ROOT_LIFECYCLE.finish_retirement(retirement));
            let _ = table_retire::quarantine_exceptional_table(PhysAddr(root.0));
            return Err(MapError::OutOfFrames);
        }
        Ok(Self {
            root: PhysAddr(root.0),
            incarnation,
            backend: KernelMapperBackend::new(&OwnerMapperCapability::new()),
        })
    }

    /// The root frame.
    pub const fn root(&self) -> PhysAddr {
        self.root
    }

    /// The registered lifetime incarnation of this root.
    pub const fn root_incarnation(&self) -> RootIncarnation {
        self.incarnation
    }

    fn raw_mapper_with_identity(
        &mut self,
        identity: u64,
    ) -> Result<OwnerKernelMapper<'_>, MapError> {
        let authority = OwnerMapperCapability::new();
        self.backend.mapper(self.root, identity, &authority)
    }

    /// A mapper over this address space with the architecture's descriptor encoding.
    pub fn mapper(&mut self) -> Result<AddressSpaceMapper<'_>, MapError> {
        let inner = self.raw_mapper_with_identity(self.incarnation.raw())?;
        Ok(AddressSpaceMapper { inner })
    }
}

/// Private ownership token created only by `AddressSpace::drop` after the address space is no
/// longer reachable. Copied physical roots or incarnation numbers cannot mint it.
pub(crate) struct RootTeardown {
    root: PhysAddr,
    incarnation: RootIncarnation,
}

impl RootTeardown {
    pub(crate) fn into_parts(self) -> (PhysAddr, RootIncarnation) {
        (self.root, self.incarnation)
    }
}

impl AddressSpace {
    /// Consume the address space and retire its root with an optional pre-published marker.
    pub(crate) fn retire_with(self, retirement: Option<Retirement<'static>>) {
        let this = core::mem::ManuallyDrop::new(self);
        let teardown = RootTeardown {
            root: this.root,
            incarnation: this.incarnation,
        };
        match retirement {
            Some(retirement) => table_retire::retire_address_space_pending(teardown, retirement),
            None => table_retire::retire_address_space(teardown),
        }
    }
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        table_retire::retire_address_space(RootTeardown {
            root: self.root,
            incarnation: self.incarnation,
        });
    }
}

/// Sealed owner data passed only to the private retirement constructor in `table_retire`.
/// Its fields and constructor are private to this module; sibling modules cannot forge it.
pub(crate) struct SealedRemoval {
    tables: DetachedTables,
    lease: RootLease<'static>,
    root: PhysAddr,
    incarnation: RootIncarnation,
    operation: u64,
}

impl SealedRemoval {
    pub(crate) fn into_parts(
        self,
    ) -> (
        DetachedTables,
        RootLease<'static>,
        PhysAddr,
        RootIncarnation,
        u64,
    ) {
        (
            self.tables,
            self.lease,
            self.root,
            self.incarnation,
            self.operation,
        )
    }
}

/// Owner that binds table removal to an actual address space and the global root lease before
/// the first pruning operation. The detached collection is private; callers cannot replace,
/// extract, or relabel it.
#[must_use]
pub(crate) struct RemovalOwner {
    root: PhysAddr,
    incarnation: RootIncarnation,
    lease: Option<RootLease<'static>>,
    tables: Option<DetachedTables>,
    operation: u64,
    failed: bool,
}

impl RemovalOwner {
    /// Begin a bound removal for `aspace` by acquiring the global registry lease here.
    pub(crate) fn begin(aspace: &AddressSpace, start: u64, len: u64) -> Option<Self> {
        let root = aspace.root();
        let incarnation = aspace.root_incarnation();
        let lease = ROOT_LIFECYCLE.lease_root(root.0, incarnation)?;
        if !ROOT_LIFECYCLE.validate_active_binding(root.0, incarnation) {
            return None;
        }
        let tables = DetachedTables::begin_removal(root, incarnation.raw(), start, len)?;
        let operation = table_retire::next_retirement_operation()?;
        Some(Self {
            root,
            incarnation,
            lease: Some(lease),
            tables: Some(tables),
            operation,
            failed: false,
        })
    }

    fn trace_context(&self) -> frame::RetirementTraceContext {
        frame::RetirementTraceContext::new(self.root.0, self.incarnation.raw(), self.operation)
    }

    fn check_binding_live(&self) -> bool {
        let root = self.root.0;
        ROOT_LIFECYCLE.validate_active_binding(root, self.incarnation)
            && self.lease.as_ref().is_some_and(|lease| {
                lease.root() == root && lease.incarnation() == self.incarnation
            })
            && self.tables.as_ref().is_some_and(|tables| {
                tables.root() == Some(self.root) && tables.identity() == self.incarnation.raw()
            })
    }

    fn check_address_space(&self, aspace: &AddressSpace) -> bool {
        aspace.root() == self.root
            && aspace.root_incarnation() == self.incarnation
            && self.check_binding_live()
    }

    /// Remove one 4 KiB leaf from this owner's address space, detaching empty tables into its
    /// private bound collection. Any error makes the removal terminal.
    pub(crate) fn unmap_page(
        &mut self,
        aspace: &mut AddressSpace,
        virt: VirtAddr,
    ) -> Result<PhysAddr, MapError> {
        if self.failed || !self.check_address_space(aspace) {
            self.failed = true;
            return Err(MapError::RemovalBinding);
        }
        let mut mapper = match aspace.raw_mapper_with_identity(self.incarnation.raw()) {
            Ok(mapper) => mapper,
            Err(error) => {
                self.failed = true;
                return Err(error);
            }
        };
        let trace_context = self.trace_context();
        let Some(tables) = self.tables.as_mut() else {
            self.failed = true;
            return Err(MapError::RemovalBinding);
        };
        let _trace_scope = frame::enter_retirement_trace_context(trace_context);
        let result = mapper.unmap_retiring(virt, tables);
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    /// Remove a 4 KiB range from this owner's address space. Partial errors make the owner
    /// terminal so only quarantine is available.
    pub(crate) fn unmap_range(
        &mut self,
        aspace: &mut AddressSpace,
        virt: VirtAddr,
        len: u64,
    ) -> Result<UnmapRange, MapError> {
        if self.failed || !self.check_address_space(aspace) {
            self.failed = true;
            return Err(MapError::RemovalBinding);
        }
        let mut mapper = match aspace.raw_mapper_with_identity(self.incarnation.raw()) {
            Ok(mapper) => mapper,
            Err(error) => {
                self.failed = true;
                return Err(error);
            }
        };
        let trace_context = self.trace_context();
        let Some(tables) = self.tables.as_mut() else {
            self.failed = true;
            return Err(MapError::RemovalBinding);
        };
        let _trace_scope = frame::enter_retirement_trace_context(trace_context);
        let result = mapper.unmap_range_retiring(virt, len, tables);
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    /// Read-only count of detached table frames still owned by this removal.
    pub(crate) fn detached_len(&self) -> usize {
        self.tables.as_ref().map_or(0, DetachedTables::len)
    }

    /// Read-only membership check for a frame identity; grants no release authority.
    pub(crate) fn contains_detached_frame(&self, frame: PhysAddr) -> bool {
        self.tables
            .as_ref()
            .is_some_and(|tables| tables.contains_frame(frame))
    }

    /// True once a removal error made this owner terminal for quarantine only.
    pub(crate) fn is_failed(&self) -> bool {
        self.failed
    }

    /// Seal the removal and convert it into a single-use completion owner.
    pub(crate) fn seal(mut self) -> Option<PendingTableRetirement> {
        if self.failed || !self.check_binding_live() {
            self.fail_quarantine();
            return None;
        }
        let (Some(tables), Some(lease)) = (self.tables.take(), self.lease.take()) else {
            self.fail_quarantine();
            return None;
        };
        let sealed = SealedRemoval {
            tables,
            lease,
            root: self.root,
            incarnation: self.incarnation,
            operation: self.operation,
        };
        match table_retire::pending_from_sealed(sealed) {
            Ok(pending) => Some(pending),
            Err(quarantined) => {
                drop(quarantined);
                None
            }
        }
    }

    /// Explicitly abandon this removal into a quarantine guard without completing it.
    pub(crate) fn abandon(mut self) -> table_retire::QuarantinedTables {
        let tables = self.tables.take();
        let lease = self.lease.take();
        table_retire::abandon_owner(tables, lease)
    }

    fn fail_quarantine(&mut self) {
        let tables = self.tables.take();
        let lease = self.lease.take();
        let guard = table_retire::abandon_owner(tables, lease);
        drop(guard);
    }
}

impl Drop for RemovalOwner {
    fn drop(&mut self) {
        if self.tables.is_some() || self.lease.is_some() {
            self.fail_quarantine();
        }
    }
}
