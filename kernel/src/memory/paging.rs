// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Kernel page tables: build the kernel's own address space, switch to it and reclaim loader
//! memory.
//!
//! The loader's tables are replaced after the frame allocator exists. The new root maps the
//! complete HHDM (2 MiB pages where alignment allows), the four kernel image segments with their
//! final permissions, and the boot stack (inside `.bss`, so it is part of the data mapping; no
//! separate guard page is possible without unmapping unrelated `.bss` objects).
//!
//! x86-64 switches `CR3` to a single new root; aarch64 switches `TTBR1_EL1` to the new kernel
//! root and points `TTBR0_EL1` at a zeroed table (no user half yet), through the break-before-make
//! sequence in `arch::aarch64::mmu`, and marks memory-map MMIO regions with the device-nGnRnE
//! attribute instead of normal memory.
//!
//! The `BootInfo`, command line and memory map are copied into kernel-owned statics before
//! `LoaderReclaimable` frames are returned to the frame allocator. The initfs stays
//! `KernelAndModules` and is never freed.

use core::cell::UnsafeCell;
use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_arch = "aarch64")]
use raven_abi::layout::aarch64::HHDM_BASE;
#[cfg(target_arch = "x86_64")]
use raven_abi::layout::x86_64::HHDM_BASE;
use raven_bootinfo::{BootInfo, MemoryKind, MemoryRegion, PhysRange};
use raven_rmm::{
    Encoding, Entry, FrameAllocator as RmmFrameAllocator, MapError, Mapper, PageFlags, PageSize,
    PageTable, PhysAddr, PhysMemory, TlbFlusher, VirtAddr, page_align_down, page_align_up,
};

use crate::boot::BootData;
use crate::kprintln;
use crate::memory::frame;

/// Maximum memory-map entries kept in kernel-owned memory.
const MAX_MEMORY_MAP: usize = 512;
/// Command-line buffer size required by the ticket.
const CMDLINE_MAX: usize = 1024;

struct BootInfoCell(UnsafeCell<BootInfo>);

// SAFETY: the cell is written once during single-CPU paging init and read-only afterwards.
unsafe impl Sync for BootInfoCell {}

static BOOT_INFO: BootInfoCell = BootInfoCell(UnsafeCell::new(BootInfo::zeroed()));

const ZERO_REGION: MemoryRegion = MemoryRegion {
    base: 0,
    len: 0,
    kind: 0,
    reserved: 0,
};

struct MemoryMapCell(UnsafeCell<[MemoryRegion; MAX_MEMORY_MAP]>);

// SAFETY: the array is written once during paging init and read-only afterwards.
unsafe impl Sync for MemoryMapCell {}

static MEMORY_MAP: MemoryMapCell = MemoryMapCell(UnsafeCell::new([ZERO_REGION; MAX_MEMORY_MAP]));

struct CmdlineCell(UnsafeCell<[u8; CMDLINE_MAX]>);

// SAFETY: the buffer is written once during paging init and read-only afterwards; `boot::validate`
// only reads it.
unsafe impl Sync for CmdlineCell {}

static CMDLINE: CmdlineCell = CmdlineCell(UnsafeCell::new([0; CMDLINE_MAX]));

/// Active kernel root frame, or zero before [`init`].
static KERNEL_ROOT: AtomicU64 = AtomicU64::new(0);
/// Lifetime incarnation of the x86-64 kernel root.
#[cfg(target_arch = "x86_64")]
static KERNEL_ROOT_TOKEN: AtomicU64 = AtomicU64::new(0);

/// aarch64 TTBR0 root used by kernel threads and for an empty user space.
#[cfg(target_arch = "aarch64")]
static EMPTY_USER_ROOT: AtomicU64 = AtomicU64::new(0);
/// Lifetime incarnation of the aarch64 empty user root.
#[cfg(target_arch = "aarch64")]
static EMPTY_USER_ROOT_TOKEN: AtomicU64 = AtomicU64::new(0);

/// Why paging initialisation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PagingError {
    /// A mapper operation failed.
    Map(MapError),
    /// No frame was available for the root table.
    OutOfFrames,
    /// The command line does not fit the 1 KiB static buffer.
    CmdlineTooLong,
    /// The memory map does not fit the static array.
    TooManyRegions,
    /// A kernel static is outside the loaded image.
    BadKernelAddress,
    /// An address calculation overflowed.
    Overflow,
    /// The HHDM base does not match the architecture contract.
    HhdmMismatch,
    /// The freshly built kernel tables contain a writable and executable page.
    #[cfg_attr(target_arch = "x86_64", allow(dead_code))]
    // Only the aarch64 init audits tables.
    WxViolation,
    /// The optional `frames_selftest=1` frame-allocator soak failed.
    FrameSelftest,
}

impl fmt::Display for PagingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PagingError::Map(error) => write!(f, "page mapping failed: {error}"),
            PagingError::OutOfFrames => f.write_str("out of frames"),
            PagingError::CmdlineTooLong => f.write_str("command line does not fit 1 KiB"),
            PagingError::TooManyRegions => f.write_str("memory map does not fit 512 entries"),
            PagingError::BadKernelAddress => f.write_str("kernel static outside the image"),
            PagingError::Overflow => f.write_str("address overflow"),
            PagingError::HhdmMismatch => f.write_str("HHDM base mismatch"),
            PagingError::WxViolation => f.write_str("writable executable page in kernel tables"),
            PagingError::FrameSelftest => f.write_str("frame allocator soak failed"),
        }
    }
}

impl From<MapError> for PagingError {
    fn from(error: MapError) -> Self {
        PagingError::Map(error)
    }
}

/// Build the direct map around reserved module pages while the root is still inactive.
/// No live block needs to be split, so table frames and the stack stay accessible.
fn map_direct_memory<T: TlbFlusher, E: raven_rmm::Encoding>(
    mapper: &mut Mapper<'_, KernelFrameAllocator, KernelPhysMemory, T, E>,
    map: &[MemoryRegion],
    reserved: Option<PhysRange>,
) -> Result<u64, PagingError> {
    let mut mapped = 0u64;
    for region in map {
        if region.len == 0 || region.kind() == Some(MemoryKind::BadMemory) {
            continue;
        }
        // MMIO regions keep the loader's device-nGnRnE attribute on aarch64.
        let flags = if cfg!(target_arch = "aarch64") && region.kind() == Some(MemoryKind::Mmio) {
            PageFlags::kernel_device()
        } else {
            PageFlags::kernel_rw()
        };
        let end = region
            .base
            .checked_add(region.len)
            .ok_or(PagingError::Overflow)?;
        let mut ranges = [region.base..end, end..end];
        if let Some(reserved) = reserved {
            let reserved_end = reserved.end().ok_or(PagingError::Overflow)?;
            if reserved.base < end && reserved_end > region.base {
                ranges = [region.base..reserved.base, reserved_end..end];
            }
        }
        for range in ranges.into_iter().filter(|range| !range.is_empty()) {
            let address = HHDM_BASE
                .checked_add(range.start)
                .ok_or(PagingError::Overflow)?;
            let virt = VirtAddr::new(address).ok_or(MapError::NotCanonical)?;
            let len = range.end.saturating_sub(range.start);
            mapper.map_fresh_range(virt, PhysAddr(range.start), len, flags)?;
            mapped = mapped.saturating_add(len);
        }
    }
    Ok(mapped)
}

/// Page-table frames currently allocated through [`KernelFrameAllocator`] (test-only metric).
static PAGE_TABLE_FRAMES: AtomicU64 = AtomicU64::new(0);

/// Page-table frames currently allocated (K449 test-only metric).
#[allow(dead_code)] // Retained for the next diagnostic image; the sampler zeroed the column (20a6cb182).
pub fn page_table_frames() -> u64 {
    PAGE_TABLE_FRAMES.load(Ordering::Acquire)
}

/// Page-table frames handed to the frame allocator in one bounded batch.
const PAGE_TABLE_FREE_BATCH: usize = 32;

static TABLE_RELEASE_FAILURES: AtomicU64 = AtomicU64::new(0);

/// Number of page-table frames the frame allocator refused to release (diagnostic).
#[allow(dead_code)]
pub fn table_release_failures() -> u64 {
    TABLE_RELEASE_FAILURES.load(Ordering::Acquire)
}

/// Release completion-confirmed page-table frames in bounded batches.
///
/// The live table counter is updated only for frames the allocator actually returned. A frame
/// the allocator rejects stays owned/allocated and is counted as a failed release rather than
/// being silently lost or double-freed. Release requires an `AllocatorReleaseAuthority` minted
/// only by a validated completed or whole-root retirement owner in `table_retire`.
pub(crate) fn release_page_table_frames(
    _authority: &crate::memory::table_retire::AllocatorReleaseAuthority,
    frames: &[PhysAddr],
) -> usize {
    if frames.is_empty() {
        return 0;
    }
    // Hardware completion is not sufficient for software page-table readers: a walker may have
    // retained a child-table physical address across the shootdown interrupt. The epoch advance
    // and reader drain happen before any frame can enter the allocator batch.
    crate::memory::table_reader::quiesce_readers();
    let mut released = 0usize;
    let mut batch = [frame::PhysAddr(0); PAGE_TABLE_FREE_BATCH];
    for chunk in frames.chunks(PAGE_TABLE_FREE_BATCH) {
        let mut count = 0usize;
        for (slot, physical) in batch.iter_mut().zip(chunk.iter()) {
            *slot = frame_phys(*physical);
            count = count.saturating_add(1);
        }
        let Some(slice) = batch.get(..count) else {
            let failed = u64::try_from(count).unwrap_or(u64::MAX);
            TABLE_RELEASE_FAILURES.fetch_add(failed, Ordering::AcqRel);
            continue;
        };
        let freed = frame::free_batch(slice);
        if freed > 0 {
            let freed_u64 = u64::try_from(freed).unwrap_or(u64::MAX);
            let _ = PAGE_TABLE_FRAMES.fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                Some(count.saturating_sub(freed_u64))
            });
            released = released.saturating_add(freed);
        }
        let failed = count.saturating_sub(freed);
        if failed > 0 {
            let failed_u64 = u64::try_from(failed).unwrap_or(u64::MAX);
            let first = TABLE_RELEASE_FAILURES.fetch_add(failed_u64, Ordering::AcqRel);
            if first == 0 {
                kprintln!("paging: {failed} page-table frames rejected by allocator");
            }
        }
    }
    released
}

/// A frame allocator backed by the kernel's own bitmap allocator.
pub struct KernelFrameAllocator;

impl RmmFrameAllocator for KernelFrameAllocator {
    fn allocate(&mut self) -> Option<PhysAddr> {
        let physical = frame::alloc_zeroed_frame().map(rmm_phys);
        if physical.is_some() {
            PAGE_TABLE_FRAMES.fetch_add(1, Ordering::AcqRel);
        }
        physical
    }

    fn free(&mut self, frame: PhysAddr) {
        let _ = PAGE_TABLE_FRAMES.fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
            count.checked_sub(1)
        });
        let _ = frame::free_frame(frame_phys(frame));
    }
}

/// Direct-map access used by the mapper.
pub struct KernelPhysMemory;

impl PhysMemory for KernelPhysMemory {
    fn phys_to_virt(&self, phys: PhysAddr) -> *mut u8 {
        frame::phys_to_virt(frame_phys(phys))
    }
}

/// TLB invalidation for the active kernel tables.
pub struct KernelTlb;

#[cfg(target_arch = "x86_64")]
impl TlbFlusher for KernelTlb {
    fn flush(&mut self, virt: VirtAddr) {
        // SAFETY: `invlpg` is a ring-0 instruction that only invalidates one TLB entry.
        unsafe {
            core::arch::asm!(
                "invlpg [{}]",
                in(reg) virt.data(),
                options(nostack, preserves_flags),
            );
        }
    }

    fn flush_all(&mut self) {
        // SAFETY: reloading CR3 with its current value invalidates non-global TLB entries; it does
        // not change the address space.
        unsafe {
            core::arch::asm!(
                "mov rax, cr3",
                "mov cr3, rax",
                out("rax") _,
                options(nostack, preserves_flags),
            );
        }
    }
}

#[cfg(target_arch = "aarch64")]
impl TlbFlusher for KernelTlb {
    fn flush(&mut self, virt: VirtAddr) {
        crate::arch::mmu::tlb_flush_page(virt.data());
    }

    fn flush_range(&mut self, start: VirtAddr, len: u64) {
        // One `dsb ishst`/`dsb ish` pair around the whole walk, never one barrier pair per leaf
        // (FreeBSD `pmap_invalidate_range`).
        crate::arch::mmu::tlb_flush_range(start.data(), len);
    }

    fn flush_all(&mut self) {
        crate::arch::mmu::tlb_flush_all();
    }
}

/// Publish page-table writes before the new root becomes active.
///
/// FreeBSD `pmap_qenter` stores every fresh leaf and then issues one `dsb(ishst)` when the old
/// entries were invalid. No TLB invalidation is needed: a leaf that was never present has no
/// cached translation to remove.
#[cfg(target_arch = "aarch64")]
fn publish_table_writes() {
    // SAFETY: DSB ISHST is a memory barrier with no memory operand.
    unsafe {
        core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
    }
}

#[cfg(target_arch = "x86_64")]
fn publish_table_writes() {}

/// TLB backend for a root that is not active yet.
///
/// Fresh leaves are published with the architecture ordering barrier once per batch. There is no
/// translation to invalidate because the root has never been installed (FreeBSD `pmap_qenter`,
/// old entries invalid: one `dsb(ishst)` and no `tlbi`).
struct InactiveKernelTlb;

impl TlbFlusher for InactiveKernelTlb {
    fn flush(&mut self, _virt: VirtAddr) {
        publish_table_writes();
    }

    fn flush_range(&mut self, _start: VirtAddr, _len: u64) {
        publish_table_writes();
    }

    fn flush_all(&mut self) {}
}

/// The kernel mapper over the active root.
#[cfg(target_arch = "x86_64")]
pub type KernelMapper<'a> = Mapper<'a, KernelFrameAllocator, KernelPhysMemory, KernelTlb>;

/// The kernel mapper over the active TTBR1 root.
#[cfg(target_arch = "aarch64")]
pub type KernelMapper<'a> =
    Mapper<'a, KernelFrameAllocator, KernelPhysMemory, KernelTlb, raven_rmm::Aarch64Encoding>;

/// Run `operation` with a mapper over the active kernel root.
pub fn with_kernel_mapper<R>(
    operation: impl FnOnce(&mut KernelMapper<'_>) -> R,
) -> Result<R, MapError> {
    let root = kernel_root().ok_or(MapError::OutOfFrames)?;
    let mut allocator = KernelFrameAllocator;
    let memory = KernelPhysMemory;
    let mut tlb = KernelTlb;
    #[cfg(target_arch = "x86_64")]
    let mut mapper = Mapper::new(root, &mut allocator, &memory, &mut tlb)?;
    #[cfg(target_arch = "aarch64")]
    let mut mapper = Mapper::with_encoding(root, &mut allocator, &memory, &mut tlb)?;
    Ok(operation(&mut mapper))
}

/// Build and activate the kernel address space.
///
/// Must be called after [`crate::memory::frame::init`]. Returns the pointer to the copied
/// `BootInfo` that later boot stages must use.
#[cfg(target_arch = "x86_64")]
pub fn init(
    data: &BootData,
    module_range: Option<PhysRange>,
) -> Result<*const BootInfo, PagingError> {
    if data.info.hhdm_offset != HHDM_BASE {
        return Err(PagingError::HhdmMismatch);
    }
    copy_boot_data(data)?;
    let fixture = crate::module::reserve_mapping_fixture(data.cmdline)?;
    let kernel_offset = data
        .info
        .kernel_virt_base
        .checked_sub(data.info.kernel_phys_base)
        .ok_or(PagingError::BadKernelAddress)?;

    let root = frame::alloc_zeroed_frame().ok_or(PagingError::OutOfFrames)?;
    let root_incarnation = match crate::memory::root_lifecycle::ROOT_LIFECYCLE.register_root(root.0)
    {
        Ok(incarnation) => incarnation,
        Err(_) => {
            let _ = frame::free_frame(root);
            return Err(PagingError::OutOfFrames);
        }
    };
    let mut allocator = KernelFrameAllocator;
    let memory = KernelPhysMemory;
    let mut tlb = InactiveKernelTlb;
    let mut mapper = Mapper::new(rmm_phys(root), &mut allocator, &memory, &mut tlb)?;

    let hhdm_bytes = map_direct_memory(&mut mapper, data.memory_map, module_range.or(fixture))?;
    map_kernel_image(&mut mapper, kernel_offset)?;
    activate(root, root_incarnation);
    KERNEL_ROOT.store(root.0, Ordering::Release);
    KERNEL_ROOT_TOKEN.store(root_incarnation.raw(), Ordering::Release);
    if let Some(reserved) = fixture {
        crate::module::mapping_selftest(reserved)?;
    }

    let reclaimed_frames = {
        #[cfg(target_arch = "x86_64")]
        crate::arch::acpi::capture_early(data.info.acpi_rsdp);
        reclaim_loader()
    };
    let reclaimed_bytes = reclaimed_frames.saturating_mul(frame::PAGE_SIZE);
    kprintln!(
        "paging: kernel tables active (HHDM {} MiB, reclaimed {} MiB)",
        hhdm_bytes >> 20,
        reclaimed_bytes >> 20
    );
    Ok(boot_info_ptr())
}

/// Build and activate the kernel address space (aarch64).
///
/// Builds a kernel-owned TTBR1 root with the HHDM (device attributes for the memory map's MMIO
/// regions), remaps the kernel image segments with their final permissions, then switches both
/// TTBRs through the break-before-make sequence and reclaims the loader's frames. TTBR0 receives
/// a zeroed table that stays the kernel's empty user root; user processes install their own
/// TTBR0 root on the first context switch (S14c).
#[cfg(target_arch = "aarch64")]
pub fn init(
    data: &BootData,
    module_range: Option<PhysRange>,
) -> Result<*const BootInfo, PagingError> {
    if data.info.hhdm_offset != HHDM_BASE {
        return Err(PagingError::HhdmMismatch);
    }
    copy_boot_data(data)?;
    let fixture = crate::module::reserve_mapping_fixture(data.cmdline)?;
    let kernel_offset = data
        .info
        .kernel_virt_base
        .checked_sub(data.info.kernel_phys_base)
        .ok_or(PagingError::BadKernelAddress)?;

    crate::arch::mmu::init_mair_tcr();

    let root = frame::alloc_zeroed_frame().ok_or(PagingError::OutOfFrames)?;
    let user_root = frame::alloc_zeroed_frame().ok_or(PagingError::OutOfFrames)?;
    let user_root_incarnation =
        match crate::memory::root_lifecycle::ROOT_LIFECYCLE.register_root(user_root.0) {
            Ok(incarnation) => incarnation,
            Err(_) => {
                let _ = frame::free_frame(root);
                let _ = frame::free_frame(user_root);
                return Err(PagingError::OutOfFrames);
            }
        };
    let mut allocator = KernelFrameAllocator;
    let memory = KernelPhysMemory;
    let mut tlb = InactiveKernelTlb;
    let mut mapper: Mapper<
        '_,
        KernelFrameAllocator,
        KernelPhysMemory,
        InactiveKernelTlb,
        raven_rmm::Aarch64Encoding,
    > = Mapper::with_encoding(rmm_phys(root), &mut allocator, &memory, &mut tlb)?;

    let excluded = module_range.or(fixture);
    let hhdm_bytes = map_direct_memory(&mut mapper, data.memory_map, excluded)?;

    // AAVMF does not describe the platform UART frame in the UEFI memory map, but the console is
    // reached through the HHDM: map it with device attributes when the map lacks it, exactly as
    // the S12 loader does before the handoff.
    const PL011_PHYS: u64 = 0x0900_0000;
    let pl011_virt = HHDM_BASE
        .checked_add(PL011_PHYS)
        .ok_or(PagingError::Overflow)?;
    let pl011_virt = VirtAddr::new(pl011_virt).ok_or(MapError::NotCanonical)?;
    let pl011_excluded = excluded.is_some_and(|range| {
        (range.base..range.base.saturating_add(range.len)).contains(&PL011_PHYS)
    });
    if mapper.translate(pl011_virt).is_none() && !pl011_excluded {
        mapper.map(
            pl011_virt,
            rmm_phys(frame::PhysAddr(PL011_PHYS)),
            PageFlags::kernel_device(),
            PageSize::Size4K,
        )?;
    }

    // The Pi firmware can place its display buffer in the GPU memory hole, outside the FDT
    // /memory regions. Map that handoff range before the TTBR switch so the kernel logger's HDMI
    // mirror remains valid in the new address space.
    #[cfg(raven_pi4)]
    if let Some((fb_base, fb_len)) = crate::arch::aarch64::fb::framebuffer_range() {
        let start = page_align_down(fb_base);
        let end = page_align_up(fb_base.checked_add(fb_len).ok_or(PagingError::Overflow)?)
            .ok_or(PagingError::Overflow)?;
        let virt = HHDM_BASE.checked_add(start).ok_or(PagingError::Overflow)?;
        let virt = VirtAddr::new(virt).ok_or(MapError::NotCanonical)?;
        if mapper.translate(virt).is_none() {
            mapper.map_fresh_range(
                virt,
                rmm_phys(frame::PhysAddr(start)),
                end.checked_sub(start).ok_or(PagingError::Overflow)?,
                PageFlags::kernel_rw(),
            )?;
        }
    }

    map_kernel_image(&mut mapper, kernel_offset)?;
    // The switch runs in the kernel image mapping, which is identical in the old (loader) and new
    // tables, so instruction fetch cannot miss while the roots change.
    activate(root, user_root, user_root_incarnation);
    KERNEL_ROOT.store(root.0, Ordering::Release);
    EMPTY_USER_ROOT.store(user_root.0, Ordering::Release);
    EMPTY_USER_ROOT_TOKEN.store(user_root_incarnation.raw(), Ordering::Release);
    if let Some(reserved) = fixture {
        crate::module::mapping_selftest(reserved)?;
    }

    if wx_violations() != 0 {
        return Err(PagingError::WxViolation);
    }

    let reclaimed_frames = reclaim_loader();
    let reclaimed_bytes = reclaimed_frames.saturating_mul(frame::PAGE_SIZE);
    kprintln!(
        "paging: kernel tables active (HHDM {} MiB, reclaimed {} MiB)",
        hhdm_bytes >> 20,
        reclaimed_bytes >> 20
    );
    Ok(boot_info_ptr())
}

/// The active kernel root frame.
pub fn kernel_root() -> Option<PhysAddr> {
    let root = KERNEL_ROOT.load(Ordering::Acquire);
    (root != 0).then_some(PhysAddr(root))
}

/// The x86-64 kernel root's lifetime incarnation.
#[cfg(target_arch = "x86_64")]
pub fn kernel_root_incarnation() -> Option<crate::memory::root_lifecycle::RootIncarnation> {
    let token = KERNEL_ROOT_TOKEN.load(Ordering::Acquire);
    (token != 0).then_some(crate::memory::root_lifecycle::RootIncarnation::from_raw(
        token,
    ))
}

/// The aarch64 TTBR0 root that maps no user pages (kernel threads and a released process).
#[cfg(target_arch = "aarch64")]
pub fn empty_user_root() -> Option<PhysAddr> {
    let root = EMPTY_USER_ROOT.load(Ordering::Acquire);
    (root != 0).then_some(PhysAddr(root))
}

/// The aarch64 empty user root's lifetime incarnation.
#[cfg(target_arch = "aarch64")]
pub fn empty_user_root_incarnation() -> Option<crate::memory::root_lifecycle::RootIncarnation> {
    let token = EMPTY_USER_ROOT_TOKEN.load(Ordering::Acquire);
    (token != 0).then_some(crate::memory::root_lifecycle::RootIncarnation::from_raw(
        token,
    ))
}

/// The incarnation of the root kernel threads install on this architecture.
pub fn kernel_thread_root_incarnation() -> Option<crate::memory::root_lifecycle::RootIncarnation> {
    #[cfg(target_arch = "x86_64")]
    {
        kernel_root_incarnation()
    }
    #[cfg(target_arch = "aarch64")]
    {
        empty_user_root_incarnation()
    }
}

/// The copied BootInfo.
pub fn boot_info_ptr() -> *const BootInfo {
    BOOT_INFO.0.get()
}

/// The copied memory map.
pub fn memory_map() -> &'static [MemoryRegion] {
    let length = usize::try_from(copied_info().memory_map_len).unwrap_or(0);
    let length = length.min(MAX_MEMORY_MAP);
    // SAFETY: the static array was filled during init and is immutable afterwards; `length` was
    // validated at copy time and is clamped to the array bound.
    unsafe { core::slice::from_raw_parts(MEMORY_MAP.0.get().cast::<MemoryRegion>(), length) }
}

/// The copied command line.
pub fn cmdline() -> &'static str {
    let info = copied_info();
    let length = usize::try_from(info.cmdline.len)
        .unwrap_or(0)
        .min(CMDLINE_MAX);
    // SAFETY: the bytes were copied from the UTF-8 command line validated by `boot::validate`
    // and are immutable after init; `length` is bounded by the static buffer.
    unsafe {
        core::str::from_utf8_unchecked(core::slice::from_raw_parts(
            CMDLINE.0.get().cast::<u8>(),
            length,
        ))
    }
}

/// The heap virtual base plus `offset`.
#[cfg(target_arch = "x86_64")]
fn heap_base(offset: u64) -> Result<u64, MapError> {
    raven_abi::layout::x86_64::KERNEL_HEAP_BASE
        .checked_add(offset)
        .ok_or(MapError::NotCanonical)
}

/// The heap virtual base plus `offset`.
#[cfg(target_arch = "aarch64")]
fn heap_base(offset: u64) -> Result<u64, MapError> {
    raven_abi::layout::aarch64::KERNEL_HEAP_BASE
        .checked_add(offset)
        .ok_or(MapError::NotCanonical)
}

/// Map `len` bytes of freshly allocated frames at `HEAP_BASE + offset` with RW+NX flags.
pub fn map_heap_range(offset: u64, len: u64) -> Result<(), MapError> {
    let length = page_align_up(len).ok_or(MapError::NotCanonical)?;
    let base = heap_base(offset)?;
    heap_frames(length, base)
}

/// Unmap `len` bytes of previously mapped heap frames and return them to the allocator.
pub fn unmap_heap_range(offset: u64, len: u64) -> Result<(), MapError> {
    let length = page_align_up(len).ok_or(MapError::NotCanonical)?;
    let base = heap_base(offset)?;
    rollback_heap_frames(base, length);
    Ok(())
}

/// Frames per heap allocation/mapping batch. Bounds the allocator lock window to 64 frames.
const HEAP_BATCH_FRAMES: usize = 64;

/// Shared body of [`map_heap_range`]: map `length` bytes of fresh frames at `base`.
///
/// Frames are allocated in bounded batches under one allocator lock and published with one range
/// invalidation per batch (FreeBSD `pmap_qenter`: store the fresh leaves, then one `dsb(ishst)`).
/// Any failure unwinds the pages mapped by this call and returns their frames.
fn heap_frames(length: u64, base: u64) -> Result<(), MapError> {
    let mut mapped = 0u64;
    while mapped < length {
        let remaining = length.saturating_sub(mapped);
        let pages = usize::try_from((remaining / frame::PAGE_SIZE).min(HEAP_BATCH_FRAMES as u64))
            .map_err(|_| MapError::NotCanonical)?;
        let mut frames = [frame::PhysAddr(0); HEAP_BATCH_FRAMES];
        let Some(batch) = frames.get_mut(..pages) else {
            return Err(MapError::OutOfFrames);
        };
        let count = frame::alloc_zeroed_batch(batch);
        if count == 0 {
            rollback_heap_frames(base, mapped);
            return Err(MapError::OutOfFrames);
        }
        let virt = VirtAddr::new(base.checked_add(mapped).ok_or(MapError::NotCanonical)?)
            .ok_or(MapError::NotCanonical)?;
        let mut rmm_frames = [PhysAddr(0); HEAP_BATCH_FRAMES];
        for (slot, frame) in rmm_frames.iter_mut().zip(frames.iter()) {
            *slot = rmm_phys(*frame);
        }
        let Some(rmm_batch) = rmm_frames.get(..count) else {
            for frame in frames.iter().take(count) {
                let _ = frame::free_frame(*frame);
            }
            rollback_heap_frames(base, mapped);
            return Err(MapError::OutOfFrames);
        };
        let result = with_kernel_mapper(|mapper| {
            mapper.map_fresh_pages(virt, rmm_batch, PageFlags::kernel_rw())
        })
        .and_then(|leaves| leaves);
        if let Err(error) = result {
            for frame in frames.iter().take(count) {
                let _ = frame::free_frame(*frame);
            }
            rollback_heap_frames(base, mapped);
            return Err(error);
        }
        mapped = mapped.saturating_add((count as u64).saturating_mul(frame::PAGE_SIZE));
    }
    Ok(())
}

/// Remove and free the heap pages mapped before a failed batch.
fn rollback_heap_frames(base: u64, mapped: u64) {
    if mapped == 0 {
        return;
    }
    let _ = with_kernel_mapper(|mapper| {
        let mut offset = 0u64;
        while offset < mapped {
            let Some(address) = base.checked_add(offset) else {
                return;
            };
            let Some(virt) = VirtAddr::new(address) else {
                return;
            };
            if let Ok(physical) = mapper.unmap(virt) {
                let _ = frame::free_frame(frame_phys(physical));
            }
            offset = offset.saturating_add(frame::PAGE_SIZE);
        }
    });
}

/// Count pages that are both writable and executable in the active kernel tables.
#[cfg(target_arch = "x86_64")]
pub fn wx_violations() -> u64 {
    let Some(root) = kernel_root() else {
        return u64::MAX;
    };
    let memory = KernelPhysMemory;
    let mut count = 0u64;
    walk_wx(PageTable::new(root, 3), &memory, &mut count);
    count
}

/// Count pages that are both writable and executable in the active kernel tables (aarch64).
#[cfg(target_arch = "aarch64")]
pub fn wx_violations() -> u64 {
    let Some(root) = kernel_root() else {
        return u64::MAX;
    };
    let memory = KernelPhysMemory;
    let mut count = 0u64;
    walk_wx_aarch64(PageTable::new(root, 3), &memory, &mut count);
    count
}

/// Run the `selftest=paging` checks (x86-64; the aarch64 paging checks run in `init`).
#[cfg(target_arch = "x86_64")]
pub fn selftest() {
    let test_address = match VirtAddr::new(0x0000_0000_5000_0000) {
        Some(address) => address,
        None => {
            kprintln!("selftest: paging failed (bad test address)");
            crate::boot::exit_qemu(0x11);
        }
    };
    let frame = match frame::alloc_zeroed_frame() {
        Some(frame) => frame,
        None => {
            kprintln!("selftest: paging failed (out of frames)");
            crate::boot::exit_qemu(0x11);
        }
    };
    let result = with_kernel_mapper(|mapper| {
        mapper.map(
            test_address,
            rmm_phys(frame),
            PageFlags::user_rw(),
            PageSize::Size4K,
        )?;
        // SAFETY: the mapping was just installed in the active kernel page table and is writable
        // from ring 0; the address is page aligned and mapped for one byte.
        unsafe {
            (test_address.data() as *mut u8).write_volatile(0x5a);
        }
        // SAFETY: same mapping, read back the byte just written.
        let value = unsafe { (test_address.data() as *const u8).read_volatile() };
        if value != 0x5a {
            return Err(MapError::NotMapped);
        }
        mapper.protect(test_address, PageFlags::user_ro())?;
        let (physical, flags, size) = mapper.translate(test_address).ok_or(MapError::NotMapped)?;
        if physical != rmm_phys(frame) || size != PageSize::Size4K || flags.is_writable() {
            return Err(MapError::NotMapped);
        }
        mapper.unmap(test_address)?;
        Ok(())
    });
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) | Err(error) => {
            kprintln!("selftest: paging failed ({error})");
            crate::boot::exit_qemu(0x11);
        }
    }
    let _ = frame::free_frame(frame);
    kprintln!("selftest: paging ok");
    let violations = wx_violations();
    kprintln!("paging: wx-violations={violations}");
    if violations != 0 {
        crate::boot::exit_qemu(0x11);
    }
}

/// User-half root entries; the upper half is shared kernel state or unused for TTBR0.
const USER_ROOT_ENTRIES: usize = 256;
/// Frames accumulated by recursive root destruction before one batched release.
const ROOT_FREE_BATCH: usize = 32;

/// True when the root lifetime protocol has an explicit inactive state for `root`.
///
/// The caller must have published the retirement marker and waited for any in-progress switch
/// away first. The query then proves that no CPU publishes or is switching to/from the root and
/// no deferred-operation lease retains the incarnation. A never-published root has no current,
/// transition or lease entry and therefore satisfies the same inactive proof.
fn root_unreferenced(
    root: PhysAddr,
    incarnation: crate::memory::root_lifecycle::RootIncarnation,
) -> bool {
    let aligned = root.0 & !(frame::PAGE_SIZE - 1);
    if aligned == 0 {
        return false;
    }
    if kernel_root().is_some_and(|kernel| (kernel.0 & !(frame::PAGE_SIZE - 1)) == aligned) {
        return false;
    }
    crate::memory::root_lifecycle::ROOT_LIFECYCLE.root_inactive(incarnation)
}

/// Retire architecture translation state for a root proven inactive and about to be released.
///
/// x86-64 reloads CR3 on every switch and user leaves are not global, so the architectural
/// departure already invalidated its translations. AArch64 retires the root's ASID lease and
/// performs a completed broadcast all-ASID/global invalidation under the ASID assignment
/// interlock before any old intermediate table or the root frame can return to the allocator.
fn retire_root_translations(root: PhysAddr) {
    #[cfg(target_arch = "aarch64")]
    {
        let _ = crate::arch::mmu::retire_user_root(root.0);
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = root;
    }
}

/// Count the attached user-half table frames rooted at `root`, including the root.
fn count_user_table_tree<E: Encoding>(root: PhysAddr, memory: &KernelPhysMemory) -> u64 {
    let root_table = PageTable::new(root, E::PAGE_LEVELS.saturating_sub(1) as u8);
    let mut count = 1u64;
    let mut index = 0usize;
    while index < USER_ROOT_ENTRIES {
        let Some(entry) = root_table.entry_acquire(memory, index) else {
            index = index.saturating_add(1);
            continue;
        };
        if entry_is_child::<E>(entry, root_table.level()) {
            count = count.saturating_add(count_table_tree::<E>(
                entry.address(),
                root_table.level().saturating_sub(1),
                memory,
            ));
        }
        index = index.saturating_add(1);
    }
    count
}

fn count_table_tree<E: Encoding>(
    table_phys: PhysAddr,
    level: u8,
    memory: &KernelPhysMemory,
) -> u64 {
    let table = PageTable::new(table_phys, level);
    let mut count = 1u64;
    if level == 0 {
        return count;
    }
    let mut index = 0usize;
    while index < raven_rmm::PAGE_ENTRIES {
        let Some(entry) = table.entry_acquire(memory, index) else {
            index = index.saturating_add(1);
            continue;
        };
        if entry_is_child::<E>(entry, table.level()) {
            count = count.saturating_add(count_table_tree::<E>(
                entry.address(),
                level.saturating_sub(1),
                memory,
            ));
        }
        index = index.saturating_add(1);
    }
    count
}

fn entry_is_child<E: Encoding>(entry: Entry, level: u8) -> bool {
    E::is_present(entry.raw()) && E::is_table(entry.raw(), level)
}

/// Accumulates detached table frames for one bounded release batch during root destruction.
struct RootReleaseBatch {
    permit: crate::memory::table_retire::RootReleasePermit,
    frames: [PhysAddr; ROOT_FREE_BATCH],
    len: usize,
}

impl RootReleaseBatch {
    const fn new(permit: crate::memory::table_retire::RootReleasePermit) -> Self {
        Self {
            permit,
            frames: [PhysAddr(0); ROOT_FREE_BATCH],
            len: 0,
        }
    }

    fn push(&mut self, frame: PhysAddr) {
        if self.len >= ROOT_FREE_BATCH {
            self.flush();
        }
        if let Some(slot) = self.frames.get_mut(self.len) {
            *slot = frame;
            self.len = self.len.saturating_add(1);
        } else {
            // Capacity was flushed immediately above; retain ownership if that invariant is
            // ever broken by counting the frame as a failed release instead of dropping it.
            TABLE_RELEASE_FAILURES.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn flush(&mut self) {
        if self.len == 0 {
            return;
        }
        let slice = self.frames.get(..self.len).unwrap_or(&[]);
        let _ = self.permit.release_frames(slice);
        self.len = 0;
    }
}

impl Drop for RootReleaseBatch {
    fn drop(&mut self) {
        // Any early return that abandons a root-release batch still releases the frames it
        // already detached under the validated whole-root permit.
        self.flush();
    }
}

/// Detach and release a user-subtree whose root completion is already confirmed.
///
/// Returns true when every child entry was cleared and its frame moved into `batch`; false means
/// a parent entry could not be cleared and the tree rooted at this table must stay retained.
fn detach_user_subtree<E: Encoding>(
    table_phys: PhysAddr,
    level: u8,
    root_entries: usize,
    memory: &KernelPhysMemory,
    batch: &mut RootReleaseBatch,
) -> bool {
    let table = PageTable::new(table_phys, level);
    if level == 0 {
        return true;
    }
    let mut complete = true;
    let mut index = 0usize;
    while index < root_entries {
        let Some(entry) = table.entry_acquire(memory, index) else {
            index = index.saturating_add(1);
            continue;
        };
        if entry_is_child::<E>(entry, level) {
            let child = entry.address();
            if table.set_entry(memory, index, Entry::from_raw(0)) {
                let child_level = level.saturating_sub(1);
                if detach_user_subtree::<E>(
                    child,
                    child_level,
                    raven_rmm::PAGE_ENTRIES,
                    memory,
                    batch,
                ) {
                    batch.push(child);
                } else {
                    // Keep the child attached if its own subtree could not be fully detached.
                    let _ = table.set_entry_release(memory, index, entry);
                    complete = false;
                }
            } else {
                complete = false;
            }
        }
        index = index.saturating_add(1);
    }
    complete
}

fn free_user_tables_generic<E: Encoding>(
    root: PhysAddr,
    incarnation: crate::memory::root_lifecycle::RootIncarnation,
    memory: &KernelPhysMemory,
) {
    let aligned = root.0 & !(frame::PAGE_SIZE - 1);
    let can_retire = aligned != 0
        && !kernel_root().is_some_and(|kernel| (kernel.0 & !(frame::PAGE_SIZE - 1)) == aligned);
    if !can_retire {
        let tables = count_user_table_tree::<E>(root, memory);
        crate::memory::table_retire::quarantine_root(root, tables);
        return;
    }
    let Ok(retirement) =
        crate::memory::root_lifecycle::ROOT_LIFECYCLE.begin_retirement(aligned, incarnation)
    else {
        // Without a retirement marker no activation exclusion can be established; retain the
        // whole tree in the fail-stop quarantine instead of risking reuse.
        let tables = count_user_table_tree::<E>(root, memory);
        crate::memory::table_retire::quarantine_root(root, tables);
        return;
    };
    // A switch already in progress remains represented until its hardware write, final
    // synchronization and publication complete. Destruction waits for that architectural
    // departure before deciding whether the root is inactive.
    crate::memory::root_lifecycle::ROOT_LIFECYCLE.wait_for_switch_departure(incarnation);
    let disposition = crate::memory::protect_complete::root_retirement_disposition(
        !root_unreferenced(root, incarnation),
    );
    if disposition == crate::memory::protect_complete::FrameDisposition::Quarantine {
        let tables = count_user_table_tree::<E>(root, memory);
        crate::memory::table_retire::quarantine_root(root, tables);
        // Keeping `retirement` without finish leaves the incarnation retiring forever so the
        // quarantined root can never be activated later.
        return;
    }
    // New activations are refused and the architectural switch-away completed. Retire the
    // root's translation context before detaching or releasing any table frame; on AArch64 this
    // synchronizes with ASID assignment/rollover and completes the broadcast invalidation that
    // also covers cached intermediate descriptors and global TTBR0 entries.
    retire_root_translations(root);
    let Some(permit) =
        crate::memory::table_retire::RootReleasePermit::after_quiet_retirement(root, incarnation)
    else {
        // The root stopped satisfying the inactive/incarnation proof; retain the tree.
        let tables = count_user_table_tree::<E>(root, memory);
        crate::memory::table_retire::quarantine_root(root, tables);
        return;
    };
    let mut batch = RootReleaseBatch::new(permit);
    let complete = detach_user_subtree::<E>(
        root,
        E::PAGE_LEVELS.saturating_sub(1) as u8,
        USER_ROOT_ENTRIES,
        memory,
        &mut batch,
    );
    if complete {
        // The tree is detached and no CPU/lease references it. Invalidate the old incarnation
        // before returning any frame to the allocator: stale admissions stay refused, the old
        // marker cannot follow a recycled frame, and the frame cannot be reused before this
        // retirement completion.
        crate::memory::root_lifecycle::ROOT_LIFECYCLE.finish_retirement(retirement);
        batch.push(root);
        batch.flush();
    } else {
        let tables = count_user_table_tree::<E>(root, memory);
        crate::memory::table_retire::quarantine_root(root, tables);
        batch.flush();
    }
}

/// Free the user half of an address-space root, including the root frame.
///
/// Mapped data frames are not freed; their ownership belongs to the address space owner. A root
/// that is still published on any CPU is retained in the quarantine ledger instead of freed.
/// The child tables are detached under one cleared parent entry at a time and released only
/// after the root-quiescence proof completed the architecture walk requirement.
#[allow(dead_code)] // Consumed by `AddressSpace::drop`.
pub fn free_user_tables(
    root: PhysAddr,
    incarnation: crate::memory::root_lifecycle::RootIncarnation,
) {
    let memory = KernelPhysMemory;
    #[cfg(target_arch = "x86_64")]
    free_user_tables_generic::<raven_rmm::X86_64Encoding>(root, incarnation, &memory);
    #[cfg(target_arch = "aarch64")]
    free_user_tables_generic::<raven_rmm::Aarch64Encoding>(root, incarnation, &memory);
}

#[cfg(target_arch = "x86_64")]
fn walk_wx(table: PageTable, memory: &KernelPhysMemory, count: &mut u64) {
    for index in 0..512 {
        let Some(entry) = table.entry_acquire(memory, index) else {
            continue;
        };
        if !entry.is_present() {
            continue;
        }
        if table.level() == 0 || entry.is_huge() {
            let flags = entry.flags();
            if flags.is_writable() && flags.is_executable() {
                *count = count.saturating_add(1);
            }
        } else if let Some(child) = table.next(memory, index) {
            walk_wx(child, memory, count);
        }
    }
}

/// aarch64 W^X audit: walk the TTBR1 root and count writable executable leaves.
///
/// Uses the aarch64 encoding helpers because the raw descriptor bits (UXN/PXN) differ from the
/// x86-64 NX bit that [`Entry::flags`] exposes.
#[cfg(target_arch = "aarch64")]
fn walk_wx_aarch64(table: PageTable, memory: &KernelPhysMemory, count: &mut u64) {
    use raven_rmm::Aarch64Encoding as E;
    use raven_rmm::Encoding;
    for index in 0..512 {
        let Some(entry) = table.entry_acquire(memory, index) else {
            continue;
        };
        if !E::is_present(entry.raw()) {
            continue;
        }
        if table.level() == 0 || !E::is_table(entry.raw(), table.level()) {
            let (_address, flags, _size) = E::decode(entry.raw(), table.level());
            if flags.is_writable() && flags.is_executable() {
                *count = count.saturating_add(1);
            }
        } else {
            walk_wx_aarch64(
                PageTable::new(entry.address(), table.level().saturating_sub(1)),
                memory,
                count,
            );
        }
    }
}

fn copy_boot_data(data: &BootData) -> Result<(), PagingError> {
    let cmdline_length = data.cmdline.len();
    if cmdline_length > CMDLINE_MAX {
        return Err(PagingError::CmdlineTooLong);
    }
    let map_length = data.memory_map.len();
    if map_length > MAX_MEMORY_MAP {
        return Err(PagingError::TooManyRegions);
    }

    let cmdline_virtual = CMDLINE.0.get() as u64;
    let map_virtual = MEMORY_MAP.0.get() as u64;
    let cmdline_physical = kernel_phys(&data.info, cmdline_virtual)?;
    let map_physical = kernel_phys(&data.info, map_virtual)?;

    // SAFETY: the destination statics are owned by the kernel and are larger than the copied
    // ranges (checked above); the source ranges were validated by `boot::validate`.
    unsafe {
        if cmdline_length != 0 {
            core::ptr::copy_nonoverlapping(
                data.cmdline.as_ptr(),
                CMDLINE.0.get().cast::<u8>(),
                cmdline_length,
            );
        }
        core::ptr::copy_nonoverlapping(
            data.memory_map.as_ptr(),
            MEMORY_MAP.0.get().cast::<MemoryRegion>(),
            map_length,
        );
    }

    let mut info = data.info;
    info.cmdline = if cmdline_length == 0 {
        PhysRange { base: 0, len: 0 }
    } else {
        PhysRange {
            base: cmdline_physical,
            len: cmdline_length as u64,
        }
    };
    info.memory_map_base = map_physical;
    info.memory_map_len = map_length as u64;
    // SAFETY: the cell is written once during single-CPU init before it is published.
    unsafe {
        BOOT_INFO.0.get().write(info);
    }
    // Configure the per-CPU frame magazines and run the optional frame soak from the command
    // line. This runs after `frame::init` and needs no mapped frames of its own.
    let cmdline = crate::cmdline::CmdLine::parse(data.cmdline);
    let frames_percpu = !matches!(
        cmdline.get("frames_percpu"),
        Some("off" | "0" | "false" | "no")
    );
    frame::set_percpu_enabled(frames_percpu);
    if cmdline.get("frames_selftest").is_some() && !frame::selftest() {
        return Err(PagingError::FrameSelftest);
    }
    Ok(())
}

fn copied_info() -> &'static BootInfo {
    // SAFETY: the cell is written once during init and only read afterwards.
    unsafe { &*BOOT_INFO.0.get() }
}

fn kernel_phys(info: &BootInfo, virtual_address: u64) -> Result<u64, PagingError> {
    virtual_address
        .checked_sub(info.kernel_virt_base)
        .and_then(|offset| info.kernel_phys_base.checked_add(offset))
        .ok_or(PagingError::BadKernelAddress)
}

fn reclaim_loader() -> u64 {
    let mut frames = 0u64;
    for region in memory_map() {
        if region.kind() == Some(MemoryKind::LoaderReclaimable) {
            frames = frames.saturating_add(frame::free_range(region.base, region.len));
        }
    }
    frames
}

unsafe extern "C" {
    static __text_start: u8;
    static __text_end: u8;
    static __rodata_start: u8;
    static __rodata_end: u8;
    static __data_start: u8;
    static __data_end: u8;
    static __bss_start: u8;
    static __bss_end: u8;
    static __boot_stack_bottom: u8;
    static __boot_stack_top: u8;
}

fn map_kernel_image<T: TlbFlusher, E: raven_rmm::Encoding>(
    mapper: &mut Mapper<'_, KernelFrameAllocator, KernelPhysMemory, T, E>,
    kernel_offset: u64,
) -> Result<(), PagingError> {
    let segments = [
        (
            core::ptr::addr_of!(__text_start) as u64,
            core::ptr::addr_of!(__text_end) as u64,
            PageFlags::kernel_rx(),
        ),
        (
            core::ptr::addr_of!(__rodata_start) as u64,
            core::ptr::addr_of!(__rodata_end) as u64,
            PageFlags::kernel_ro(),
        ),
        (
            core::ptr::addr_of!(__data_start) as u64,
            core::ptr::addr_of!(__data_end) as u64,
            PageFlags::kernel_rw(),
        ),
        (
            core::ptr::addr_of!(__bss_start) as u64,
            core::ptr::addr_of!(__bss_end) as u64,
            PageFlags::kernel_rw(),
        ),
    ];
    for (start, end, flags) in segments {
        map_segment(mapper, start, end, flags, kernel_offset)?;
    }

    // The boot stack lives inside `.bss` and is therefore covered by the writable data mapping.
    // A guard page below it would require unmapping unrelated `.bss` objects, so it is omitted.
    let stack_bottom = core::ptr::addr_of!(__boot_stack_bottom) as u64;
    let stack_top = core::ptr::addr_of!(__boot_stack_top) as u64;
    let bss_start = core::ptr::addr_of!(__bss_start) as u64;
    let bss_end = core::ptr::addr_of!(__bss_end) as u64;
    if stack_bottom < bss_start
        || stack_top > bss_end
        || stack_top <= stack_bottom
        || !stack_bottom.is_multiple_of(frame::PAGE_SIZE)
    {
        return Err(PagingError::BadKernelAddress);
    }
    Ok(())
}

fn map_segment<T: TlbFlusher, E: raven_rmm::Encoding>(
    mapper: &mut Mapper<'_, KernelFrameAllocator, KernelPhysMemory, T, E>,
    start: u64,
    end: u64,
    flags: PageFlags,
    kernel_offset: u64,
) -> Result<(), PagingError> {
    if end <= start {
        return Ok(());
    }
    let start = page_align_down(start);
    let end = page_align_up(end).ok_or(PagingError::Overflow)?;
    let length = end.checked_sub(start).ok_or(PagingError::Overflow)?;
    let physical = start
        .checked_sub(kernel_offset)
        .ok_or(PagingError::BadKernelAddress)?;
    let virt = VirtAddr::new(start).ok_or(MapError::NotCanonical)?;
    mapper
        .map_fresh_range(virt, rmm_phys(frame::PhysAddr(physical)), length, flags)
        .map(|_leaves| ())
        .map_err(PagingError::Map)
}

#[cfg(target_arch = "x86_64")]
fn activate(root: frame::PhysAddr, incarnation: crate::memory::root_lifecycle::RootIncarnation) {
    let Ok(activation) =
        crate::memory::root_lifecycle::ROOT_LIFECYCLE.begin_activation(0, root.0, incarnation)
    else {
        crate::arch::halt();
    };
    // SAFETY: `wrmsr`/`rdmsr`/CR manipulation are ring-0 operations; the root was built by the
    // mapper, EFER.NXE is already set by the loader and is set idempotently here, and CR0.WP only
    // enables write protection for supervisor writes to read-only pages.
    unsafe {
        core::arch::asm!(
            "mov ecx, 0xC0000080",
            "rdmsr",
            "bts eax, 11",
            "wrmsr",
            out("eax") _,
            out("edx") _,
            out("ecx") _,
            options(nostack, preserves_flags),
        );
        let cr0: u64;
        core::arch::asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        core::arch::asm!(
            "mov cr0, {}",
            in(reg) cr0 | (1u64 << 16),
            options(nomem, nostack, preserves_flags),
        );
        core::arch::asm!(
            "mov cr3, {}",
            in(reg) root.0,
            options(nomem, nostack, preserves_flags),
        );
        core::arch::asm!(
            "mov rax, cr3",
            "mov cr3, rax",
            out("rax") _,
            options(nostack, preserves_flags),
        );
    }
    crate::memory::root_lifecycle::ROOT_LIFECYCLE.complete_activation(activation);
}

/// aarch64: install the new roots through the break-before-make sequence.
///
/// # Safety
///
/// The caller must be executing in the kernel image mapping, which is identical in the old and
/// new tables; `root` is the kernel TTBR1 root and `user_root` a zeroed table.
#[cfg(target_arch = "aarch64")]
fn activate(
    root: frame::PhysAddr,
    user_root: frame::PhysAddr,
    incarnation: crate::memory::root_lifecycle::RootIncarnation,
) {
    // SAFETY: both roots were just built by this init; the switch runs from the kernel image
    // mapping, present in the loader's and the kernel's tables, so no fetch can miss while the
    // roots change.
    unsafe {
        crate::arch::mmu::switch_tables(user_root.0, root.0, incarnation);
    }
}

fn rmm_phys(phys: frame::PhysAddr) -> PhysAddr {
    PhysAddr(phys.0)
}

fn frame_phys(phys: PhysAddr) -> frame::PhysAddr {
    frame::PhysAddr(phys.0)
}

const _: () = {
    assert!(CMDLINE_MAX == 1024);
    assert!(MAX_MEMORY_MAP == 512);
};
