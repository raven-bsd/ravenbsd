// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Driver objects: the root device capability, MMIO regions and boot blobs.

#[cfg(target_arch = "x86_64")]
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, Rights};
use raven_bootinfo::MemoryKind;
use spin::Mutex;

use crate::kprintln;
use crate::memory::{frame, paging};
use crate::process::handle::{MemObject, MmioRegion, Object};
use crate::process::{self, Process};
use crate::syscall::SyscallFrame;
use crate::usercopy::copy_to_user;
use raven_usercopy::UserSlice;

/// `BOOT_BLOB` kind: the ACPI bundle.
pub const BLOB_ACPI: u32 = 1;
/// `BOOT_BLOB` kind: the device tree (absent on x86-64).
pub const BLOB_DTB: u32 = 2;
/// `BOOT_BLOB` kind: the memory map summary.
pub const BLOB_MEMORY_MAP: u32 = 3;

/// The only defined `MMIO_CREATE` attribute set: uncached device memory (x86-64 PCD+PWT,
/// aarch64 Device-nGnRE).
pub const MMIO_ATTRS_DEFAULT: u32 = 0;

/// `DMA_ALLOC` flag: map the buffer uncached. On x86-64 the default is coherent cached
/// write-back and this flag selects the device attributes; on aarch64 it selects Normal-NC
/// (MAIR attr2) instead of the cached Normal-WB default. Contract C22.
pub const DMA_FLAG_NON_CACHEABLE: u32 = raven_abi::syscall::DMA_FLAG_NON_CACHEABLE;
/// `DMA_ALLOC` flag: fail with `ENOTSUP` unless the device's DMA domain is protected.
pub const DMA_FLAG_REQUIRE_ISOLATED: u32 = raven_abi::syscall::DMA_FLAG_REQUIRE_ISOLATED;
/// All valid `DMA_ALLOC` flags.
pub const DMA_FLAGS_MASK: u32 = raven_abi::syscall::DMA_FLAGS_MASK;
/// `DmaInfo.flags`: the kernel cannot claim DMA isolation for this buffer.
pub const DMA_INFO_UNPROTECTED: u32 = raven_abi::syscall::DMA_INFO_UNPROTECTED;
/// `DmaInfo.flags`: an IOMMU enforces the device's DMA domain.
pub const DMA_INFO_ISOLATED: u32 = raven_abi::syscall::DMA_INFO_ISOLATED;
/// `DmaInfo.flags`: a hardware inbound window bounds the device's bus address range.
pub const DMA_INFO_WINDOW: u32 = raven_abi::syscall::DMA_INFO_WINDOW;
/// `DmaInfo.flags`: the buffer is cached and every transfer must be bracketed by `DMA_SYNC`.
pub const DMA_INFO_SYNC_REQUIRED: u32 = raven_abi::syscall::DMA_INFO_SYNC_REQUIRED;
/// Default per-process DMA budget.
pub const DMA_PER_PROCESS_LIMIT: u64 = 64 * 1024 * 1024;

/// How the hardware confines a device's DMA domain.
///
/// Contract C22 names exactly three classes. `Window` is a range limit, not per-device
/// translation: the donor NetBSD `bcm2838_pcie.c` `bus_dmatag_subregion` confines the device to
/// a 3 GiB region but gives no per-device address space; only a real IOMMU domain is `Iommu`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmaIsolation {
    /// No enforceable confinement: the device sees CPU physical addresses.
    None,
    /// A machine-wide hardware inbound window bounds the bus address range.
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    // Built only by the aarch64 dma-ranges path.
    Window,
    /// A per-device IOMMU translation domain enforces the mapping.
    Iommu,
}

impl DmaIsolation {
    /// The single `DmaInfo.flags` isolation class for this domain.
    pub const fn info_flag(self) -> u32 {
        match self {
            Self::None => DMA_INFO_UNPROTECTED,
            Self::Window => DMA_INFO_WINDOW,
            Self::Iommu => DMA_INFO_ISOLATED,
        }
    }

    /// Stable text for the boot log and the qtest serial evidence.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "unprotected",
            Self::Window => "window",
            Self::Iommu => "isolated",
        }
    }
}

/// The DMA domain of a device capability.
///
/// x86-64 uses the identity domain or a per-device VT-d domain. On aarch64 the machine domain is
/// derived from the live device tree's `dma-ranges`; QEMU `virt` has no `dma-ranges` (and AAVMF
/// exposes no DTB) and stays identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmaDomain {
    /// Added to physical addresses to produce bus addresses.
    pub bus_offset: u64,
    /// One past the largest valid bus address.
    pub max_bus_addr: u64,
    /// Device accesses are coherent with the CPU without cache maintenance.
    pub coherent: bool,
    /// The confinement class the live hardware enforces for this domain.
    pub isolation: DmaIsolation,
    /// Domain id reported through `DMA_INFO` (0 for the identity and window domains).
    pub id: u16,
}

/// The no-IOMMU identity domain.
pub const DMA_DOMAIN_IDENTITY: DmaDomain = DmaDomain {
    bus_offset: 0,
    max_bus_addr: u64::MAX,
    coherent: true,
    isolation: DmaIsolation::None,
    id: 0,
};

/// Build the aarch64 machine domain from a `dma-ranges` window.
///
/// The window is a range limit, so the resulting class is `Window`; it is never `Iommu`. The
/// function is compiled for the aarch64 kernel and for host unit tests of the derivation.
#[cfg(any(target_arch = "aarch64", test))]
fn window_domain(bus_base: u64, cpu_base: u64, size: u64) -> DmaDomain {
    DmaDomain {
        bus_offset: bus_base.wrapping_sub(cpu_base),
        max_bus_addr: bus_base.saturating_add(size),
        coherent: false,
        isolation: DmaIsolation::Window,
        id: 0,
    }
}

/// The domain every allocation on this machine uses when no per-device IOMMU
/// domain applies. Initialised to identity and replaced once by the platform
/// boot path when the device tree declares `dma-ranges`.
static DMA_DOMAIN: Mutex<DmaDomain> = Mutex::new(DMA_DOMAIN_IDENTITY);

/// Per-process DMA window selected by the last aarch64 device MMIO mapping.
///
/// The Pi 4 has different DMA views behind its bus bridges (EMMC2, SCB/GENET, PCIe). The ABI has
/// no device argument on `DMA_ALLOC`, so, like the x86-64 VT-d device hint, the most recent
/// `MMIO_CREATE` supplies the window for the caller's next allocation.
#[cfg(target_arch = "aarch64")]
static DMA_HINTS: Mutex<Vec<(u64, DmaDomain)>> = Mutex::new(Vec::new());

#[cfg(target_arch = "aarch64")]
fn set_dma_hint(process_id: u64, domain: DmaDomain) {
    let mut hints = DMA_HINTS.lock();
    if let Some(slot) = hints.iter_mut().find(|(id, _)| *id == process_id) {
        slot.1 = domain;
    } else {
        hints.push((process_id, domain));
    }
}

#[cfg(target_arch = "aarch64")]
fn dma_hint(process_id: u64) -> Option<DmaDomain> {
    DMA_HINTS
        .lock()
        .iter()
        .find(|(id, _)| *id == process_id)
        .map(|(_, domain)| *domain)
}

/// The last PCI function whose MMIO region this process created.
///
/// `DMA_ALLOC` has no device argument in the S21 ABI, so the kernel binds the
/// allocation to the device whose BAR or configuration page the caller opened
/// immediately before it (the `pcid` resource sequence is bar/config, then
/// dma). Without a hint the allocation stays on the identity/unprotected path.
#[cfg(target_arch = "x86_64")]
static DEVICE_HINTS: Mutex<BTreeMap<u64, vtd::Bdf>> = Mutex::new(BTreeMap::new());

#[cfg(target_arch = "x86_64")]
#[path = "../arch/x86_64/vtd.rs"]
mod vtd;

/// A physically contiguous, zero-filled device buffer.
pub struct DmaBuffer {
    frames: Vec<u64>,
    len: u64,
    flags: u32,
    domain: DmaDomain,
    quota: Arc<AtomicU64>,
    #[cfg(target_arch = "x86_64")]
    iova: Option<u64>,
    #[cfg(target_arch = "x86_64")]
    iommu: Option<Arc<vtd::Domain>>,
}

impl DmaBuffer {
    /// Bus address of the first byte: the IOVA for a protected domain, otherwise
    /// `phys + domain.bus_offset`.
    pub fn bus_addr(&self) -> u64 {
        #[cfg(target_arch = "x86_64")]
        if let Some(iova) = self.iova {
            return iova;
        }
        self.frames
            .first()
            .copied()
            .unwrap_or(0)
            .saturating_add(self.domain.bus_offset)
    }

    /// Length in bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Allocation flags.
    pub fn flags(&self) -> u32 {
        self.flags
    }

    /// The domain this buffer was allocated against.
    pub fn domain(&self) -> DmaDomain {
        self.domain
    }

    /// Physical frame for page `index` inside the buffer.
    pub fn frame_at(&self, index: u64) -> Option<u64> {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.frames.get(index).copied())
    }

    /// Physical address of byte `offset` inside the buffer.
    #[cfg(target_arch = "aarch64")]
    pub fn physical_at(&self, offset: u64) -> Option<u64> {
        let page = offset.checked_div(frame::PAGE_SIZE)?;
        let within = offset.checked_rem(frame::PAGE_SIZE)?;
        self.frame_at(page)?.checked_add(within)
    }
}

impl Drop for DmaBuffer {
    fn drop(&mut self) {
        #[cfg(target_arch = "aarch64")]
        if self.flags & DMA_FLAG_NON_CACHEABLE != 0 {
            // Return ownership to the cached allocator only after all NC mappings are gone.
            // Do not clean here: a stale cached line must never overwrite device/NC writes.
            let address = frame::phys_to_virt(frame::PhysAddr(self.frames[0])) as u64;
            // SAFETY: the buffer still owns this contiguous, page-aligned physical range.
            unsafe { crate::arch::aarch64::mmu::dcache_invalidate_range(address, self.len) };
        }
        #[cfg(target_arch = "x86_64")]
        if let (Some(iommu), Some(iova)) = (self.iommu.as_ref(), self.iova) {
            // The domain owns the frames after this call: a confirmed invalidation
            // frees them, a delayed or failed one retains them for a later drain.
            let frames = core::mem::take(&mut self.frames);
            let _ = vtd::unmap_buffer(iommu, iova, self.len, frames, Some(Arc::clone(&self.quota)));
            return;
        }
        for physical in &self.frames {
            let _ = frame::free_frame(frame::PhysAddr(*physical));
        }
        self.quota.fetch_sub(self.len, Ordering::AcqRel);
        GLOBAL_USED.fetch_sub(self.len, Ordering::AcqRel);
    }
}

/// Global DMA budget: 25 % of usable RAM, computed once at init.
static GLOBAL_LIMIT: AtomicU64 = AtomicU64::new(0);
/// Currently allocated DMA bytes across all processes.
static GLOBAL_USED: AtomicU64 = AtomicU64::new(0);

fn dma_fail(reason: &'static [u8]) {
    crate::log::write_bytes(reason);
}

fn dma_trace_value(label: &[u8], value: u64) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut line = [0u8; 64];
    let mut at = 0usize;
    for &byte in label {
        if at < line.len() {
            line[at] = byte;
            at += 1;
        }
    }
    for &byte in b"=0x" {
        if at < line.len() {
            line[at] = byte;
            at += 1;
        }
    }
    let mut shift = 60u32;
    loop {
        let nibble = ((value >> shift) & 0xf) as usize;
        if at < line.len() {
            line[at] = HEX[nibble];
            at += 1;
        }
        if shift == 0 {
            break;
        }
        shift = shift.saturating_sub(4);
    }
    if at < line.len() {
        line[at] = b'\n';
        at += 1;
    }
    crate::log::write_bytes(&line[..at]);
}

/// Live DMA bytes across all processes (S69 cleanup evidence).
pub fn dma_in_use() -> u64 {
    GLOBAL_USED.load(Ordering::Acquire)
}

/// Size of one local APIC / IOAPIC window the kernel owns.
const APIC_WINDOW: u64 = 0x1000;

/// Mask selecting the in-page offset of a device window.
const MMIO_PAGE_MASK: u64 = 0x0fff;

/// The page-granular mapping that contains a requested device window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MmioWindow {
    /// Page-aligned physical base of the containing page(s).
    base: u64,
    /// Page-rounded mapped length covering the requested offset and length.
    len: u64,
}

/// Translate a device window into the page range a mapping must cover.
///
/// This follows the BSD sub-page device mapping rule: the mapping starts at the page containing
/// the requested base and covers every byte up to the end of the requested window. FreeBSD
/// `sys/kern/subr_devmap.c` `pmap_mapdev_attr` and NetBSD `sys/arch/aarch64/aarch64/bus_space.c`
/// `generic_bs_map` both truncate the base, round the end and map the containing pages. The
/// caller's in-page offset (`base & MMIO_PAGE_MASK`) is where the first device register lives
/// inside the returned page range.
///
/// Returns `None` for a zero length or a range whose page-rounded end overflows the physical
/// address space.
fn mmio_window(base: u64, len: u64) -> Option<MmioWindow> {
    if len == 0 {
        return None;
    }
    let offset = base & MMIO_PAGE_MASK;
    let aligned = base & !MMIO_PAGE_MASK;
    let len = len.checked_add(offset)?.checked_add(MMIO_PAGE_MASK)? & !MMIO_PAGE_MASK;
    aligned.checked_add(len)?;
    Some(MmioWindow { base: aligned, len })
}

#[cfg(target_arch = "x86_64")]
pub(crate) mod irq;
#[cfg(target_arch = "aarch64")]
#[path = "irq_aarch64.rs"]
pub(crate) mod irq;
/// Boot blobs built once during init.
struct BlobSet {
    acpi: Option<Arc<MemObject>>,
    dtb: Option<Arc<MemObject>>,
    memory_map: Option<Arc<MemObject>>,
}

static BLOBS: Mutex<Option<BlobSet>> = Mutex::new(None);

/// Build the boot blobs from the early ACPI capture and the copied memory map.
///
/// Called once from the x86-64 boot path after the heap exists. The ACPI bytes were captured
/// before loader memory was reclaimed; this step only wraps them in kernel-owned frames.
#[cfg(target_arch = "x86_64")]
pub fn init() {
    let acpi = match crate::arch::acpi::early_blob() {
        Some(bytes) => match MemObject::from_bytes(bytes) {
            Ok(object) => Some(object),
            Err(error) => {
                kprintln!("driver: acpi blob frames failed: {error:?}");
                None
            }
        },
        None => None,
    };
    *BLOBS.lock() = Some(BlobSet {
        acpi,
        dtb: None,
        memory_map: build_memory_map_blob(),
    });
    vtd::init();
    let domain = *DMA_DOMAIN.lock();
    kprintln!(
        "driver: dma class={} offset=0x{:x} max=0x{:x}",
        domain.isolation.as_str(),
        domain.bus_offset,
        domain.max_bus_addr
    );
}

/// Build the boot blobs and derive the DMA domain on aarch64.
///
/// Called once from the aarch64 boot path after the kernel page tables and heap exist. The DTB
/// is copied into kernel-owned frames so a later `BOOT_BLOB` kind 2 does not depend on loader
/// memory; the `/soc` `dma-ranges` window becomes this machine's single DMA domain.
#[cfg(target_arch = "aarch64")]
pub fn init_aarch64(gicd: u64, gicc: u64, uart: u64) {
    *PLATFORM_OWNED.lock() = [gicd, gicc, uart];
    let dtb =
        crate::arch::aarch64::fdt::dtb_slice().and_then(|bytes| {
            match MemObject::from_bytes(bytes) {
                Ok(object) => Some(object),
                Err(error) => {
                    kprintln!("driver: dtb blob frames failed: {error:?}");
                    None
                }
            }
        });
    // aarch64 devices do not snoop the CPU cache. Even without a firmware `dma-ranges` window the
    // identity domain is non-coherent, so a cached allocation must be bracketed by `DMA_SYNC`.
    let domain = match crate::arch::aarch64::fdt::platform_dma_window() {
        Some(window) => window_domain(window.bus_base, window.cpu_base, window.size),
        None => DmaDomain {
            coherent: false,
            ..DMA_DOMAIN_IDENTITY
        },
    };
    *DMA_DOMAIN.lock() = domain;
    kprintln!(
        "driver: dma class={} offset=0x{:x} max=0x{:x}",
        domain.isolation.as_str(),
        domain.bus_offset,
        domain.max_bus_addr
    );
    let acpi = match crate::arch::pcie::acpi_boot_blob() {
        Some(bytes) => match MemObject::from_bytes(bytes) {
            Ok(object) => Some(object),
            Err(error) => {
                kprintln!("driver: acpi blob frames failed: {error:?}");
                None
            }
        },
        None => None,
    };
    *BLOBS.lock() = Some(BlobSet {
        acpi,
        dtb,
        memory_map: build_memory_map_blob(),
    });
}

/// The platform windows the kernel owns and `MMIO_CREATE` must refuse on aarch64.
#[cfg(target_arch = "aarch64")]
static PLATFORM_OWNED: Mutex<[u64; 3]> = Mutex::new([0; 3]);

/// Wrap the copied memory map in a read-only boot blob and record the global DMA budget.
fn build_memory_map_blob() -> Option<Arc<MemObject>> {
    let mut bytes = Vec::new();
    let mut usable = 0u64;
    for region in paging::memory_map() {
        if region.kind() == Some(MemoryKind::Usable) {
            usable = usable.saturating_add(region.len);
        }
        write_region(&mut bytes, *region);
    }
    GLOBAL_LIMIT.store(usable / 4, Ordering::Release);
    match MemObject::from_bytes(&bytes) {
        Ok(object) => Some(object),
        Err(error) => {
            kprintln!("driver: memory map blob frames failed: {error:?}");
            None
        }
    }
}

fn write_region(bytes: &mut Vec<u8>, region: raven_bootinfo::MemoryRegion) {
    bytes.extend_from_slice(&region.base.to_le_bytes());
    bytes.extend_from_slice(&region.len.to_le_bytes());
    bytes.extend_from_slice(&region.kind.to_le_bytes());
    bytes.extend_from_slice(&region.reserved.to_le_bytes());
}

/// Dispatch an S21a/S21b/S21c syscall.
pub fn dispatch(call: Syscall, frame: &SyscallFrame) -> Result<usize, Errno> {
    match call {
        Syscall::MMIO_CREATE => create_mmio(frame),
        Syscall::BOOT_BLOB => boot_blob(frame),
        Syscall::DMA_ALLOC => dma_alloc(frame),
        Syscall::DMA_INFO => dma_info(frame),
        Syscall::IRQ_CREATE => irq::create(frame),
        Syscall::IRQ_WAIT => irq::wait(frame),
        Syscall::IRQ_ACK => irq::ack(frame),
        _ => Err(Errno::ENOSYS),
    }
}

/// `mmio_create(root_dev, phys, len, attrs) -> Handle`.
pub fn create_mmio(frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    require_root(&caller, Handle(frame.rdi as u32))?;
    let phys = frame.rsi;
    let len = frame.rdx;
    let attrs = u32::try_from(frame.r10).map_err(|_| Errno::EINVAL)?;
    if attrs != MMIO_ATTRS_DEFAULT {
        return Err(Errno::EINVAL);
    }
    // The capability describes the caller's device window, but every mapping is page-granular.
    // Keep the requested in-page offset inside the containing page and hand `map_mmio` a
    // page-aligned base and a length that covers the whole window.
    let window = mmio_window(phys, len).ok_or(Errno::EINVAL)?;
    let end = window.base.checked_add(window.len).ok_or(Errno::EINVAL)?;
    refuse_kernel_owned(window.base, end)?;

    #[cfg(target_arch = "x86_64")]
    if vtd::available()
        && let Some(bdf) = vtd::bdf_for_range(phys, len)
    {
        DEVICE_HINTS.lock().insert(caller.id, bdf);
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(device_window) = crate::arch::aarch64::fdt::pcie_dma_window(window.base, window.len)
    {
        dma_trace_value(b"dma_hint: phys", window.base);
        dma_trace_value(b"dma_hint: bus", device_window.bus_base);
        dma_trace_value(b"dma_hint: cpu", device_window.cpu_base);
        dma_trace_value(b"dma_hint: size", device_window.size);
        set_dma_hint(
            caller.id,
            window_domain(
                device_window.bus_base,
                device_window.cpu_base,
                device_window.size,
            ),
        );
    }

    let region = Arc::new(MmioRegion::new(window.base, window.len, attrs));
    let rights = Rights::READ
        .union(Rights::WRITE)
        .union(Rights::MAP)
        .union(Rights::DUP)
        .union(Rights::TRANSFER);
    Ok(caller
        .handles
        .lock()
        .insert(Object::MmioRegion(region), rights)?
        .0 as usize)
}

/// `boot_blob(root_dev, kind) -> Handle`.
pub fn boot_blob(frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    require_root(&caller, Handle(frame.rdi as u32))?;
    let kind = u32::try_from(frame.rsi).map_err(|_| Errno::EINVAL)?;
    let object = match kind {
        BLOB_ACPI => BLOBS
            .lock()
            .as_ref()
            .and_then(|set| set.acpi.clone())
            .ok_or(Errno::ENOENT)?,
        BLOB_DTB => BLOBS
            .lock()
            .as_ref()
            .and_then(|set| set.dtb.clone())
            .ok_or(Errno::ENOENT)?,
        BLOB_MEMORY_MAP => BLOBS
            .lock()
            .as_ref()
            .and_then(|set| set.memory_map.clone())
            .ok_or(Errno::ENOENT)?,
        _ => return Err(Errno::EINVAL),
    };
    let rights = Rights::READ
        .union(Rights::MAP)
        .union(Rights::DUP)
        .union(Rights::TRANSFER);
    Ok(caller
        .handles
        .lock()
        .insert(Object::BootBlob(object), rights)?
        .0 as usize)
}

/// The caller must hold a `RootDevice` capability with `ADMIN`.
pub(crate) fn require_root(caller: &Arc<Process>, handle: Handle) -> Result<(), Errno> {
    let table = caller.handles.lock();
    match table.get(handle, Rights::ADMIN) {
        Ok(Object::RootDevice) => Ok(()),
        Ok(_) => Err(Errno::EPERM),
        Err(Errno::EACCES) => Err(Errno::EPERM),
        Err(error) => Err(error),
    }
}

/// Refuse ranges that overlap RAM, the kernel image, or the interrupt-controller windows the
/// kernel owns. Device space is everything the memory map does not report as usable-like memory.
fn refuse_kernel_owned(phys: u64, end: u64) -> Result<(), Errno> {
    for region in paging::memory_map() {
        let kind = region.kind();
        if kind == Some(MemoryKind::Reserved) || kind == Some(MemoryKind::Mmio) {
            continue;
        }
        let Some(region_end) = region.end() else {
            continue;
        };
        if phys < region_end && region.base < end {
            return Err(Errno::EPERM);
        }
    }
    // SAFETY: paging published the copied BootInfo during init and it is immutable afterwards.
    let info = unsafe { &*paging::boot_info_ptr() };
    let kernel_end = info
        .kernel_phys_base
        .checked_add(info.kernel_size)
        .ok_or(Errno::EINVAL)?;
    if phys < kernel_end && info.kernel_phys_base < end {
        return Err(Errno::EPERM);
    }
    #[cfg(target_arch = "x86_64")]
    {
        let acpi = crate::arch::acpi::info();
        if acpi.local_apic_address != 0 && overlaps(phys, end, acpi.local_apic_address, APIC_WINDOW)
        {
            return Err(Errno::EPERM);
        }
        let mut index = 0usize;
        while index < acpi.io_apic_count {
            if let Some(io_apic) = acpi.io_apics.get(index)
                && overlaps(phys, end, io_apic.address, APIC_WINDOW)
            {
                return Err(Errno::EPERM);
            }
            index = index.saturating_add(1);
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        for base in PLATFORM_OWNED.lock().iter().copied() {
            if base != 0 && overlaps(phys, end, base, APIC_WINDOW) {
                return Err(Errno::EPERM);
            }
        }
    }
    Ok(())
}

fn overlaps(a: u64, a_end: u64, b: u64, b_len: u64) -> bool {
    let Some(b_end) = b.checked_add(b_len) else {
        return false;
    };
    a < b_end && b < a_end
}

/// Enforce `DMA_FLAG_REQUIRE_ISOLATED`: only a real per-device IOMMU domain qualifies.
///
/// A hardware inbound window and the identity domain both fail `ENOTSUP`; the caller must never
/// receive a buffer it cannot have isolated.
fn require_isolated(isolation: DmaIsolation) -> Result<(), Errno> {
    match isolation {
        DmaIsolation::Iommu => Ok(()),
        DmaIsolation::None | DmaIsolation::Window => Err(Errno::ENOTSUP),
    }
}

/// `dma_alloc(root_dev, len, align, mask_bits, flags) -> Handle`.
pub fn dma_alloc(frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    require_root(&caller, Handle(frame.rdi as u32))?;
    let len = frame.rsi;
    let align = frame.rdx;
    let mask_bits = u32::try_from(frame.r10).map_err(|_| Errno::EINVAL)?;
    let flags = u32::try_from(frame.r8).map_err(|_| Errno::EINVAL)?;

    if len == 0 || !len.is_multiple_of(frame::PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    let align = if align == 0 { frame::PAGE_SIZE } else { align };
    if !align.is_multiple_of(frame::PAGE_SIZE) || !align.is_power_of_two() {
        return Err(Errno::EINVAL);
    }
    let mask_bits = if mask_bits == 0 { 32 } else { mask_bits };
    if !(20..=64).contains(&mask_bits) {
        return Err(Errno::EINVAL);
    }
    if flags & !DMA_FLAGS_MASK != 0 {
        return Err(Errno::EINVAL);
    }

    #[cfg(target_arch = "x86_64")]
    let iommu = {
        let hint = DEVICE_HINTS.lock().get(&caller.id).copied();
        match hint {
            Some(bdf) => match vtd::domain_for_bdf(bdf) {
                Ok(domain) => Some(domain),
                Err(reason) => {
                    kprintln!("vtd: domain {}: {reason}; using identity", bdf.text());
                    None
                }
            },
            None => None,
        }
    };

    #[cfg(target_arch = "x86_64")]
    let domain = match &iommu {
        Some(iommu_domain) => DmaDomain {
            bus_offset: 0,
            max_bus_addr: iommu_domain.iova_end(),
            coherent: true,
            isolation: DmaIsolation::Iommu,
            id: iommu_domain.id(),
        },
        None => *DMA_DOMAIN.lock(),
    };
    #[cfg(target_arch = "aarch64")]
    let domain = dma_hint(caller.id).unwrap_or_else(|| *DMA_DOMAIN.lock());
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let domain = *DMA_DOMAIN.lock();

    // Fail closed: a driver that asked for isolation never falls back to a window or identity
    // domain, including a VT-d machine where this allocation has no device hint.
    if flags & DMA_FLAG_REQUIRE_ISOLATED != 0 {
        require_isolated(domain.isolation)?;
    }

    let bus_limit = if mask_bits >= 64 {
        u64::MAX
    } else {
        1u64 << mask_bits
    };
    let max_frame = if domain.isolation == DmaIsolation::Iommu {
        u64::MAX / frame::PAGE_SIZE
    } else {
        let device_limit = domain.max_bus_addr.min(bus_limit);
        let Some(max_phys_end) = device_limit.checked_sub(domain.bus_offset) else {
            dma_fail(b"dma_alloc: bus offset underflow\n");
            #[cfg(target_arch = "aarch64")]
            dma_fail(if dma_hint(caller.id).is_some() {
                b"dma: source=hint\n"
            } else {
                b"dma: source=global\n"
            });
            dma_trace_value(b"dma: offset", domain.bus_offset);
            dma_trace_value(b"dma: max", domain.max_bus_addr);
            dma_trace_value(b"dma: limit", device_limit);
            dma_trace_value(b"dma: mask", u64::from(mask_bits));
            return Err(Errno::ENOMEM);
        };
        max_phys_end / frame::PAGE_SIZE
    };
    let pages = len.checked_div(frame::PAGE_SIZE).ok_or(Errno::EINVAL)?;
    if pages > max_frame || max_frame == 0 {
        dma_fail(b"dma_alloc: max frame budget\r\n");
        return Err(Errno::ENOMEM);
    }

    // Per-process and global budgets are checked atomically before any frame is taken.
    let quota = Arc::clone(&caller.dma_bytes);
    quota
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
            used.checked_add(len)
                .filter(|total| *total <= DMA_PER_PROCESS_LIMIT)
        })
        .map_err(|_| {
            dma_fail(b"dma_alloc: process quota\r\n");
            Errno::ENOMEM
        })?;
    GLOBAL_USED
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
            used.checked_add(len)
                .filter(|total| *total <= GLOBAL_LIMIT.load(Ordering::Acquire))
        })
        .map_err(|_| {
            quota.fetch_sub(len, Ordering::AcqRel);
            dma_fail(b"dma_alloc: global quota\r\n");
            Errno::ENOMEM
        })?;

    let align_pages = if domain.isolation == DmaIsolation::Iommu {
        1
    } else {
        align / frame::PAGE_SIZE
    };
    let physical = frame::alloc_contiguous(pages, align_pages, max_frame);
    let Some(physical) = physical else {
        quota.fetch_sub(len, Ordering::AcqRel);
        GLOBAL_USED.fetch_sub(len, Ordering::AcqRel);
        dma_fail(b"dma_alloc: no contiguous frames\r\n");
        return Err(Errno::ENOMEM);
    };

    // Zero the whole buffer through the HHDM; fresh frames are not trusted to be clear.
    let mut frames = Vec::with_capacity(usize::try_from(pages).unwrap_or(0));
    let mut page = 0u64;
    let mut failure = false;
    while page < pages {
        let address = physical
            .0
            .saturating_add(page.saturating_mul(frame::PAGE_SIZE));
        let pointer = frame::phys_to_virt(frame::PhysAddr(address));
        if pointer.is_null() {
            failure = true;
            break;
        }
        // SAFETY: `pointer` is the HHDM mapping of the freshly allocated frame, one page long.
        unsafe {
            core::ptr::write_bytes(pointer, 0, frame::PAGE_SIZE as usize);
        }
        frames.push(address);
        page = page.saturating_add(1);
    }
    if failure {
        for address in frames {
            let _ = frame::free_frame(frame::PhysAddr(address));
        }
        quota.fetch_sub(len, Ordering::AcqRel);
        GLOBAL_USED.fetch_sub(len, Ordering::AcqRel);
        dma_fail(b"dma_alloc: zeroing frames failed\r\n");
        return Err(Errno::ENOMEM);
    }

    #[cfg(target_arch = "aarch64")]
    if flags & DMA_FLAG_NON_CACHEABLE != 0 {
        // Handoff from the cached HHDM zeroing alias to Normal-NC users/device ownership.
        // Otherwise dirty zero cache lines can later clobber descriptors or config snapshots.
        // No kernel data accesses through the cached alias are allowed until buffer destruction.
        let address = frame::phys_to_virt(physical) as u64;
        // SAFETY: we exclusively own these freshly allocated, contiguous pages.
        unsafe { crate::arch::aarch64::mmu::dcache_clean_invalidate_range(address, len) };
    }

    #[cfg(target_arch = "x86_64")]
    let mut iova = None;
    #[cfg(target_arch = "x86_64")]
    if let Some(iommu_domain) = &iommu {
        match vtd::map_buffer(iommu_domain, &frames, len, align, bus_limit) {
            Ok(mapped) => {
                iova = Some(mapped);
                vtd::start_fault_worker();
            }
            Err(reason) => {
                for address in &frames {
                    let _ = frame::free_frame(frame::PhysAddr(*address));
                }
                quota.fetch_sub(len, Ordering::AcqRel);
                GLOBAL_USED.fetch_sub(len, Ordering::AcqRel);
                kprintln!("vtd: map failed: {reason}");
                return Err(Errno::ENOMEM);
            }
        }
    }

    let buffer = Arc::new(DmaBuffer {
        frames,
        len,
        flags,
        domain,
        quota,
        #[cfg(target_arch = "x86_64")]
        iova,
        #[cfg(target_arch = "x86_64")]
        iommu,
    });
    let rights = Rights::READ
        .union(Rights::WRITE)
        .union(Rights::MAP)
        .union(Rights::DUP)
        .union(Rights::TRANSFER);
    Ok(caller
        .handles
        .lock()
        .insert(Object::DmaBuffer(buffer), rights)?
        .0 as usize)
}

/// `dma_info(h, out) -> 0`.
pub fn dma_info(frame: &SyscallFrame) -> Result<usize, Errno> {
    #[cfg(target_arch = "x86_64")]
    vtd::poll_faults();
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let handle = Handle(frame.rdi as u32);
    let buffer = {
        let handles = caller.handles.lock();
        match handles.get(handle, Rights::READ)? {
            Object::DmaBuffer(buffer) => Arc::clone(buffer),
            _ => return Err(Errno::EBADF),
        }
    };
    let domain = buffer.domain();
    // Exactly one isolation class, plus the cache-coherence bit. A cached allocation on a
    // non-coherent domain makes `DMA_SYNC` mandatory (contract C22).
    let mut flags = domain.isolation.info_flag();
    if !domain.coherent && buffer.flags() & DMA_FLAG_NON_CACHEABLE == 0 {
        flags |= DMA_INFO_SYNC_REQUIRED;
    }
    let info = DmaInfoLayout {
        bus_addr: buffer.bus_addr(),
        len: buffer.len(),
        flags,
        pad: u32::from(domain.id),
    };
    let destination = UserSlice::new(frame.rsi, 24)?;
    let bytes = info.as_bytes();
    copy_to_user(destination, &bytes)?;
    Ok(0)
}

/// Validate the `dma_sync` byte range and operation against a buffer.
fn validate_dma_sync(buffer_len: u64, offset: u64, len: u64, op: u32) -> Result<(), Errno> {
    let end = offset.checked_add(len).ok_or(Errno::EINVAL)?;
    if end > buffer_len {
        return Err(Errno::EINVAL);
    }
    match op {
        raven_abi::syscall::DMA_SYNC_TO_DEVICE
        | raven_abi::syscall::DMA_SYNC_FROM_DEVICE
        | raven_abi::syscall::DMA_SYNC_BIDIRECTIONAL => Ok(()),
        _ => Err(Errno::EOPNOTSUPP),
    }
}

/// `dma_sync(h, offset, len, op) -> 0` (raw number [`raven_abi::syscall::DMA_SYNC`], C22).
///
/// aarch64 cleans (`TO_DEVICE`), invalidates (`FROM_DEVICE`) or cleans and invalidates
/// (`BIDIRECTIONAL`) the data cache over the range; x86-64 is coherent and needs a compiler
/// barrier only.
pub fn dma_sync(frame: &SyscallFrame) -> Result<usize, Errno> {
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let handle = Handle(frame.rdi as u32);
    let offset = frame.rsi;
    let len = frame.rdx;
    let op = u32::try_from(frame.r10).map_err(|_| Errno::EINVAL)?;
    let buffer = {
        let handles = caller.handles.lock();
        match handles.get(handle, Rights::READ)? {
            Object::DmaBuffer(buffer) => Arc::clone(buffer),
            _ => return Err(Errno::EBADF),
        }
    };
    validate_dma_sync(buffer.len(), offset, len, op)?;
    if len == 0 {
        return Ok(0);
    }
    #[cfg(target_arch = "x86_64")]
    core::sync::atomic::compiler_fence(Ordering::SeqCst);
    #[cfg(target_arch = "aarch64")]
    {
        if buffer.flags() & DMA_FLAG_NON_CACHEABLE != 0 {
            // NC buffers have no cached CPU owner during their lifetime. Synchronization is
            // ordering only; never clean the dormant HHDM alias over a device-owned buffer.
            // SAFETY: this is an unprivileged memory barrier with no memory operands.
            unsafe { core::arch::asm!("dsb sy", options(nostack, preserves_flags)) };
            return Ok(0);
        }
        let physical = buffer.physical_at(offset).ok_or(Errno::EINVAL)?;
        let address = frame::phys_to_virt(frame::PhysAddr(physical)) as u64;
        // SAFETY: the validated range lies inside a live DMA buffer, whose frames are mapped
        // Normal-WB in the kernel HHDM; the maintenance helpers align to CTR_EL0 lines and
        // complete with `dsb sy`.
        unsafe {
            match op {
                raven_abi::syscall::DMA_SYNC_TO_DEVICE => {
                    crate::arch::aarch64::mmu::dcache_clean_range(address, len)
                }
                raven_abi::syscall::DMA_SYNC_FROM_DEVICE => {
                    crate::arch::aarch64::mmu::dcache_invalidate_range(address, len)
                }
                _ => crate::arch::aarch64::mmu::dcache_clean_invalidate_range(address, len),
            }
        }
    }
    Ok(0)
}

/// The user-visible `DmaInfo` record. Its layout is fixed by the ABI syscall documentation.
#[repr(C)]
struct DmaInfoLayout {
    bus_addr: u64,
    len: u64,
    flags: u32,
    pad: u32,
}

impl DmaInfoLayout {
    fn as_bytes(&self) -> [u8; 24] {
        let mut bytes = [0u8; 24];
        let mut at = 0usize;
        for value in [self.bus_addr, self.len] {
            let end = at.checked_add(8).unwrap_or(0);
            if let Some(slot) = bytes.get_mut(at..end) {
                slot.copy_from_slice(&value.to_le_bytes());
            }
            at = end;
        }
        for value in [self.flags, self.pad] {
            let end = at.checked_add(4).unwrap_or(0);
            if let Some(slot) = bytes.get_mut(at..end) {
                slot.copy_from_slice(&value.to_le_bytes());
            }
            at = end;
        }
        bytes
    }
}

#[cfg(test)]
#[path = "mod_ut.rs"]
mod tests;
