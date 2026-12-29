// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! aarch64 MMU, TLB and cache maintenance helpers.
//!
//! The `MAIR_EL1`/`TCR_EL1` values come from `raven-rmm`'s aarch64 backend so the kernel and the
//! loader agree on attr0/attr1 (the kernel extends MAIR with attr2/attr3, which the loader does
//! not use). The TTBR switch follows the ARMv8-A break-before-make sequence: the code that
//! performs the switch runs in the kernel image mapping, which is identical in the old and the
//! new tables, so no instruction fetch can miss mid-switch.

// The cache maintenance API is required by the ticket for later use (code loading in S24, DMA
// buffers in S21d); nothing calls it in S14a yet.
#![allow(dead_code)]

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use raven_rmm::arch::aarch64::{MAIR_EL1, tcr_el1};

use crate::memory::frame::PAGE_SIZE;
use crate::memory::protect_complete::AsidTable;

/// Maximum CPUs whose current user root is tracked.
const MAX_CPUS: usize = 64;

/// Per-CPU published ASID, updated with the root switch.
static CURRENT_ASID: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// Generation-owned ASID ownership: one interrupt-safe lock around allocation and the rollover
/// invalidation, so a preemption on the holding CPU cannot re-enter the switch path and
/// self-deadlock.
static ASIDS: crate::sync::IrqSpinLock<AsidTable> = crate::sync::IrqSpinLock::new(AsidTable::new());

/// Number of ASID generations started (diagnostics).
static ASID_ROLLOVERS: AtomicU64 = AtomicU64::new(0);

/// Diagnostic cost counters for the aarch64 TLB path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TlbCostCounters {
    /// Root switches installed by [`switch_ttbr0`].
    pub switches: u64,
    /// `tlbi aside1is` instructions executed by the root switch.
    pub asid_invalidations: u64,
    /// `tlbi vaae1is` instructions executed by page and range invalidations.
    pub all_asid_pages: u64,
    /// `tlbi vae1is` instructions executed by one-ASID range invalidations.
    pub asid_pages: u64,
    /// `tlbi aside1is` bulk one-ASID invalidations.
    pub asid_flushes: u64,
    /// `tlbi vmalle1is` full invalidations.
    pub all_flushes: u64,
}

static SWITCHES: AtomicU64 = AtomicU64::new(0);
static ASID_INVALIDATIONS: AtomicU64 = AtomicU64::new(0);
static ALL_ASID_PAGES: AtomicU64 = AtomicU64::new(0);
static ASID_PAGES: AtomicU64 = AtomicU64::new(0);
static ASID_FLUSHES: AtomicU64 = AtomicU64::new(0);
static ALL_FLUSHES: AtomicU64 = AtomicU64::new(0);

/// Snapshot the diagnostic TLB cost counters.
pub fn tlb_cost_counters() -> TlbCostCounters {
    TlbCostCounters {
        switches: SWITCHES.load(Ordering::Relaxed),
        asid_invalidations: ASID_INVALIDATIONS.load(Ordering::Relaxed),
        all_asid_pages: ALL_ASID_PAGES.load(Ordering::Relaxed),
        asid_pages: ASID_PAGES.load(Ordering::Relaxed),
        asid_flushes: ASID_FLUSHES.load(Ordering::Relaxed),
        all_flushes: ALL_FLUSHES.load(Ordering::Relaxed),
    }
}

/// Page count above which one ASID-scoped or full invalidation replaces the per-page walk
/// (DragonFly `sys/platform/pc64/x86_64/pmap_inval.c` `MAX_INVAL_PAGES`).
const MAX_INVAL_PAGES: u64 = 128;

/// The TTBR0 root currently installed on `cpu`, or 0 when unknown.
///
/// The root lifetime table retains a transition until the hardware TTBR0 write and its final
/// `isb` have completed, so retirement cannot mistake the outgoing root for unreferenced.
pub fn current_user_root(cpu: usize) -> u64 {
    crate::memory::root_lifecycle::ROOT_LIFECYCLE.current_root(cpu)
}

/// The TTBR0 root currently installed on this CPU, or 0 when unknown.
pub fn local_user_root() -> u64 {
    current_user_root(crate::arch::percpu::this_cpu())
}

/// The ASID currently installed on `cpu`.
pub fn current_asid(cpu: usize) -> u8 {
    CURRENT_ASID
        .get(cpu)
        .map(|slot| slot.load(Ordering::Acquire) as u8)
        .unwrap_or(0)
}

/// Number of ASID generations started, including the initial generation.
pub fn asid_rollovers() -> u64 {
    ASID_ROLLOVERS.load(Ordering::Relaxed)
}

fn publish_user_asid(asid: u8) {
    let cpu = crate::arch::percpu::this_cpu();
    if let Some(slot) = CURRENT_ASID.get(cpu) {
        slot.store(u64::from(asid), Ordering::Release);
    }
}

/// Snapshot the ASIDs currently installed on the online CPUs.
///
/// The caller holds [`ASIDS`], so every CPU is either before or after its own switch's
/// assignment and publication: there is no window in which a CPU has been assigned an ASID but
/// the rollover cannot see it.
fn active_asids() -> [u8; MAX_CPUS] {
    let online = crate::sched::smp::online_cpus().min(MAX_CPUS);
    let mut active = [0u8; MAX_CPUS];
    let mut cpu = 0usize;
    while cpu < online {
        if let Some(slot) = active.get_mut(cpu) {
            *slot = current_asid(cpu);
        }
        cpu = cpu.saturating_add(1);
    }
    active
}

/// Resolve the ASID for `root` and publish it while [`ASIDS`] is held.
///
/// The kernel's empty user root keeps ASID 0. Every other root gets one ASID for the whole
/// generation: a CPU migrating to the root finds the existing assignment, and a root that was
/// not running at a rollover keeps its identity until the rollover invalidation reclaims it.
///
/// The active snapshot, the allocation, the rollover invalidation and the publication of the
/// assignment happen under one interlock. A rollover on another CPU therefore either sees this
/// CPU's previous installed ASID or the new assignment, never the gap between `assign` and
/// `install`, so it cannot reclaim an ASID that this CPU is about to install. A CPU that is still
/// waiting for the lock has not installed anything and its old ASID is still the published one.
fn assign_and_publish(root: u64) -> u8 {
    let empty = crate::memory::paging::empty_user_root().map(|phys| phys.0 & 0x0000_FFFF_FFFF_F000);
    if root == 0 || Some(root) == empty {
        // The fixed ASID 0 still participates in the ASID publication interlock so a rollover
        // on another CPU observes the previous installed ASID or the new zero assignment.
        let _table = ASIDS.lock();
        publish_user_asid(0);
        return 0;
    }
    let mut table = ASIDS.lock();
    let active = active_asids();
    let assignment = table.assign(root, &active);
    if assignment.rolled {
        // Reclaiming an inactive ASID is safe only after every CPU dropped the old entries: the
        // broadcast runs before the lock is released, so no CPU can install the reclaimed value
        // while a stale translation still exists.
        tlb_flush_all();
        let rollover = ASID_ROLLOVERS
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1);
        // Keep the boot log bounded; the counter carries the full rollover count.
        if rollover <= 8 || rollover.is_multiple_of(256) {
            crate::kprintln!(
                "aarch64-mmu: asid rollover generation={} asid={} rollovers={}",
                assignment.lease.generation,
                assignment.lease.asid,
                rollover
            );
        }
    }
    publish_user_asid(assignment.lease.asid);
    assignment.lease.asid
}

/// Diagnostic: true when `root` still owns `asid` in the current generation.
///
/// The ASID rollover proof calls this after installing a root and before switching away. Asking
/// the allocator is the same operation [`switch_ttbr0`] performs: a correctly retained root gets
/// its installed ASID back, while a root whose lease was reclaimed is handed a different one.
pub fn asid_ownership_intact(root: u64, asid: u8) -> bool {
    let root = root & 0x0000_FFFF_FFFF_F000;
    let mut table = ASIDS.lock();
    let active = active_asids();
    table.assign(root, &active).lease.asid == asid
}

/// Physical address width from `ID_AA64MMFR0_EL1.PARange`, capped at the 48-bit descriptor layout.
pub fn physical_bits() -> u32 {
    let value: u64;
    // SAFETY: ID_AA64MMFR0_EL1 is readable at EL1.
    unsafe {
        asm!("mrs {}, id_aa64mmfr0_el1", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    match value & 0xf {
        0 => 32,
        1 => 36,
        2 => 40,
        3 => 42,
        4 => 44,
        5 => 48,
        6 => 52,
        _ => 48,
    }
    .min(48)
}

/// Install the kernel's `MAIR_EL1` and `TCR_EL1`.
///
/// Must run before the kernel builds its own tables: table walks after the TTBR switch use these
/// attributes. attr0/attr1 equal the loader's values, so already-mapped memory keeps its
/// attributes.
pub fn init_mair_tcr() {
    let tcr = tcr_el1(physical_bits());
    // SAFETY: MAIR_EL1/TCR_EL1 are EL1 system registers; writing them before the table switch
    // means every walk after the switch sees the new attributes. The barriers order the writes
    // before any subsequent table access.
    unsafe {
        asm!(
            "msr mair_el1, {}",
            "msr tcr_el1, {}",
            "dsb sy",
            "isb",
            in(reg) MAIR_EL1,
            in(reg) tcr,
            options(nostack, preserves_flags),
        );
    }
}

/// Switch TTBR0_EL1 and TTBR1_EL1 to the kernel-owned roots.
///
/// # Safety
///
/// The caller must be executing in a mapping that is identical in the old and new tables (the
/// kernel image), `ttbr1` must be a valid kernel root built for the installed MAIR/TCR, and
/// `ttbr0` must be a zeroed table (the kernel has no user half yet). After this call the loader's
/// table frames may be reclaimed.
pub unsafe fn switch_tables(
    ttbr0: u64,
    ttbr1: u64,
    incarnation: crate::memory::root_lifecycle::RootIncarnation,
) {
    let cpu = crate::arch::percpu::this_cpu();
    let Ok(activation) =
        crate::memory::root_lifecycle::ROOT_LIFECYCLE.begin_activation(cpu, ttbr0, incarnation)
    else {
        crate::arch::halt();
    };
    // SAFETY: the caller guarantees the roots; the barrier sequence is the ARMv8-A
    // break-before-make order also used by the S12 loader on this hardware: make the new tables
    // and register writes visible, switch, then invalidate every cached translation before any
    // further access.
    unsafe {
        asm!(
            "dsb sy",
            "msr ttbr0_el1, {}",
            "msr ttbr1_el1, {}",
            "isb",
            "tlbi vmalle1",
            "dsb sy",
            "isb",
            in(reg) ttbr0,
            in(reg) ttbr1,
            options(nostack, preserves_flags),
        );
    }
    crate::memory::root_lifecycle::ROOT_LIFECYCLE.complete_activation(activation);
}

/// Switch the TTBR0 root and its generation-owned ASID.
///
/// The user half is the only part a process changes; TTBR1 keeps the kernel root. The ASID is
/// resolved from the root, not taken from the caller: a previous PID-derived value or a saved
/// `TTBR0_EL1` may name a generation that has already been reclaimed, and installing it could
/// resurrect another address space's translation.
///
/// Generation ownership removes the per-switch invalidation: a root keeps the same ASID for the
/// whole generation, and a rollover broadcasts `tlbi vmalle1is` before it reclaims an ASID
/// (OpenBSD `sys/arch/arm64/arm64/pmap.c` `pmap_rollover_asid`/`pmap_setttb`). A translation
/// tagged with this ASID therefore always belongs to this root, so installing the root again
/// needs only the architectural `dsb`/`isb` ordering.
///
/// `_requested_asid` is retained for the existing callers that still carry a saved ASID; it is
/// ignored because ownership belongs to the root's generation.
pub fn switch_ttbr0(
    root: u64,
    incarnation: crate::memory::root_lifecycle::RootIncarnation,
    _requested_asid: u16,
) -> bool {
    let root = root & 0x0000_FFFF_FFFF_F000;
    let cpu = crate::arch::percpu::this_cpu();
    let Ok(activation) =
        crate::memory::root_lifecycle::ROOT_LIFECYCLE.begin_activation(cpu, root, incarnation)
    else {
        return false;
    };
    if !activation.is_transition() {
        crate::memory::root_lifecycle::ROOT_LIFECYCLE.complete_activation(activation);
        return true;
    }
    crate::memory::root_lifecycle::switch_pause(
        crate::memory::root_lifecycle::SwitchStage::TransitionPublished,
        cpu,
    );
    // The assignment and its publication are one critical section; the hardware install follows
    // with the ASID already visible to any rollover on another CPU. Root publication is deferred
    // until after the TTBR0 write and final isb below.
    let asid = assign_and_publish(root);
    let ttbr0 = (u64::from(asid) << 48) | root;
    crate::memory::root_lifecycle::switch_pause(
        crate::memory::root_lifecycle::SwitchStage::BeforeFinalSync,
        cpu,
    );
    SWITCHES.fetch_add(1, Ordering::Relaxed);
    // SAFETY: TTBR0_EL1 is an EL1 register and the caller passes a root built by the kernel's
    // mapper. The barriers order the switch before publishing the incoming root.
    unsafe {
        asm!(
            "dsb ish",
            "msr ttbr0_el1, {}",
            "isb",
            in(reg) ttbr0,
            options(nostack, preserves_flags),
        );
    }
    crate::memory::root_lifecycle::switch_pause(
        crate::memory::root_lifecycle::SwitchStage::AfterFinalSync,
        cpu,
    );
    crate::memory::root_lifecycle::ROOT_LIFECYCLE.complete_activation(activation);
    true
}

/// Invalidate one virtual page (`tlbi vaae1is`).
pub fn tlb_flush_page(virtual_address: u64) {
    ALL_ASID_PAGES.fetch_add(1, Ordering::Relaxed);
    // SAFETY: `tlbi vaae1is` invalidates the TLB entry for one address at all ASIDs; the ARMv8-A
    // required sequence around it is the dsb/isb pair.
    unsafe {
        asm!(
            "dsb ishst",
            "tlbi vaae1is, {}",
            "dsb ish",
            "isb",
            in(reg) virtual_address >> 12,
            options(nostack, preserves_flags),
        );
    }
}

/// Invalidate a page-aligned virtual range at every ASID (`tlbi vaae1is` per page).
///
/// The remote TLB shootdown handler and the local fast path both call this. One `dsb ishst`
/// precedes the walk and one `dsb ish`/`isb` pair follows it, so the whole range is visible to
/// the page-table walker before the caller reuses the frames. A range above the donor's
/// `MAX_INVAL_PAGES` uses one full invalidate instead of a linear walk; the walk itself is
/// bounded by that same limit.
pub fn tlb_flush_range(start: u64, len: u64) {
    if len == 0 {
        return;
    }
    let pages = len.div_ceil(PAGE_SIZE);
    if pages > MAX_INVAL_PAGES {
        tlb_flush_all();
        return;
    }
    let mut address = start & !(PAGE_SIZE - 1);
    let end = start.saturating_add(len);
    // SAFETY: each `tlbi vaae1is` invalidates one VA at all ASIDs; the barriers are the ARMv8-A
    // required sequence. `address` only feeds the register and never dereferences memory.
    unsafe {
        asm!("dsb ishst", options(nostack, preserves_flags));
        while address < end {
            ALL_ASID_PAGES.fetch_add(1, Ordering::Relaxed);
            asm!(
                "tlbi vaae1is, {}",
                in(reg) address >> 12,
                options(nostack, preserves_flags),
            );
            address = address.saturating_add(PAGE_SIZE);
        }
        asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }
}

/// Invalidate every TLB entry for one ASID (`tlbi aside1is`).
///
/// Used when a range is large enough that the per-page walk costs more than the extra refills
/// from a single ASID-wide invalidation.
fn tlb_flush_asid(asid: u8) {
    ASID_FLUSHES.fetch_add(1, Ordering::Relaxed);
    // SAFETY: `tlbi aside1is` invalidates all EL1 translations for one ASID at every CPU in the
    // inner-shareable domain; the operand only carries that ASID.
    unsafe {
        asm!(
            "dsb ishst",
            "tlbi aside1is, {}",
            "dsb ish",
            "isb",
            in(reg) u64::from(asid) << 48,
            options(nostack, preserves_flags),
        );
    }
}

/// Invalidate a page-aligned virtual range for one ASID (`tlbi vae1is` per page).
///
/// A known user root changes only its own tagged translations, so the range does not need the
/// all-ASID walk. `asid == 0` means the caller has no ASID (kernel or unknown root) and falls
/// back to [`tlb_flush_range`]. A range above the donor's `MAX_INVAL_PAGES` invalidates every
/// entry for that ASID once (`tlbi aside1is`), which is the ASID-scoped form of the DragonFly
/// `pmap_inval_smp` bulk path.
pub fn tlb_flush_range_asid(start: u64, len: u64, asid: u8) {
    if len == 0 {
        return;
    }
    if asid == 0 {
        tlb_flush_range(start, len);
        return;
    }
    let pages = len.div_ceil(PAGE_SIZE);
    if pages > MAX_INVAL_PAGES {
        tlb_flush_asid(asid);
        return;
    }
    let asid_bits = u64::from(asid) << 48;
    let mut address = start & !(PAGE_SIZE - 1);
    let end = start.saturating_add(len);
    // SAFETY: each `tlbi vae1is` invalidates one VA for the named ASID; the barriers are the
    // ARMv8-A required sequence. `address` only feeds the register and never dereferences memory.
    unsafe {
        asm!("dsb ishst", options(nostack, preserves_flags));
        while address < end {
            ASID_PAGES.fetch_add(1, Ordering::Relaxed);
            asm!(
                "tlbi vae1is, {}",
                in(reg) asid_bits | ((address >> 12) & 0x0000_0FFF_FFFF_FFFF),
                options(nostack, preserves_flags),
            );
            address = address.saturating_add(PAGE_SIZE);
        }
        asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }
}

/// Invalidate every TLB entry for the current EL (`tlbi vmalle1is`).
pub fn tlb_flush_all() {
    ALL_FLUSHES.fetch_add(1, Ordering::Relaxed);
    // SAFETY: `tlbi vmalle1is` invalidates all EL1 translations at all ASIDs.
    unsafe {
        asm!(
            "dsb ishst",
            "tlbi vmalle1is",
            "dsb ish",
            "isb",
            options(nostack, preserves_flags),
        );
    }
}

/// The data/unified cache line size in bytes from `CTR_EL0.DminLine`.
fn cache_line_size() -> u64 {
    let value: u64;
    // SAFETY: CTR_EL0 is readable at EL1.
    unsafe {
        asm!("mrs {}, ctr_el0", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    4 << ((value >> 16) & 0xf)
}

/// Clean the data cache over `[address, address + len)` (`dc cvac`).
///
/// The range is a virtual range; by-address maintenance does not need cache geometry beyond the
/// line size.
///
/// # Safety
///
/// Every byte of the range must be mapped readable in the current address space.
pub unsafe fn dcache_clean_range(address: u64, len: u64) {
    let line = cache_line_size();
    let start = address & !line.wrapping_sub(1);
    let end = address.saturating_add(len);
    let mut current = start;
    while current < end {
        // SAFETY: the caller guarantees the range is mapped; `dc cvac` cleans the line holding
        // the address to the point of coherency.
        unsafe {
            asm!("dc cvac, {}", in(reg) current, options(nostack));
        }
        current = current.saturating_add(line);
    }
    // SAFETY: the completion barrier is part of the architectural maintenance sequence.
    unsafe {
        asm!("dsb sy", options(nostack, preserves_flags));
    }
}

/// Invalidate the data cache over `[address, address + len)` (`dc ivac`).
///
/// # Safety
///
/// Every byte of the range must be mapped, and the caller must not rely on any dirty line in the
/// range afterwards (invalidate discards dirty data).
pub unsafe fn dcache_invalidate_range(address: u64, len: u64) {
    let line = cache_line_size();
    let start = address & !line.wrapping_sub(1);
    let end = address.saturating_add(len);
    let mut current = start;
    while current < end {
        // SAFETY: the caller guarantees the range is mapped; `dc ivac` invalidates the line.
        unsafe {
            asm!("dc ivac, {}", in(reg) current, options(nostack));
        }
        current = current.saturating_add(line);
    }
    // SAFETY: completion barrier of the maintenance sequence.
    unsafe {
        asm!("dsb sy", options(nostack, preserves_flags));
    }
}

/// Clean and invalidate the data cache over `[address, address + len)` (`dc civac`).
///
/// # Safety
///
/// Every byte of the range must be mapped readable in the current address space.
pub unsafe fn dcache_clean_invalidate_range(address: u64, len: u64) {
    let line = cache_line_size();
    let start = address & !line.wrapping_sub(1);
    let end = address.saturating_add(len);
    let mut current = start;
    while current < end {
        // SAFETY: the caller guarantees the range is mapped; `dc civac` cleans and invalidates
        // the line in one step.
        unsafe {
            asm!("dc civac, {}", in(reg) current, options(nostack));
        }
        current = current.saturating_add(line);
    }
    // SAFETY: completion barrier of the maintenance sequence.
    unsafe {
        asm!("dsb sy", options(nostack, preserves_flags));
    }
}

/// Publish newly executable bytes to instruction fetch across the inner
/// shareable domain. The direct-map VA may differ from every EL0 alias.
/// For an aliasing I-cache invalidate the whole domain; PIPT permits IVAU
/// through the direct map. CTR_EL0 reports both line sizes independently.
///
/// # Safety
///
/// The range must be a live, mapped normal-memory frame, stable through
/// the cache maintenance and the publication of its executable PTE.
pub unsafe fn publish_code(address: u64, len: u64) {
    let ctr: u64;
    // SAFETY: CTR_EL0 is readable at EL1. All by-VA operations below use the
    // direct kernel mapping, including when installing into another process.
    unsafe {
        asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags));
        let end = address.saturating_add(len);
        if ctr & (1 << 28) == 0 {
            let line = 4u64 << ((ctr >> 16) & 15);
            let mut va = address & !line.saturating_sub(1);
            while va < end {
                asm!("dc cvau, {}", in(reg) va, options(nostack, preserves_flags));
                va = va.saturating_add(line);
            }
        }
        asm!("dsb ish", options(nostack, preserves_flags));
        if ctr & (1 << 29) == 0 {
            if (ctr >> 14) & 3 == 3 {
                let line = 4u64 << (ctr & 15);
                let mut va = address & !line.saturating_sub(1);
                while va < end {
                    asm!("ic ivau, {}", in(reg) va, options(nostack, preserves_flags));
                    va = va.saturating_add(line);
                }
            } else {
                asm!("ic ialluis", options(nostack, preserves_flags));
            }
            asm!("dsb ish", options(nostack, preserves_flags));
        }
        asm!("isb", options(nostack, preserves_flags));
    }
}

/// Invalidate the entire instruction cache (`ic iallu`).
///
/// Required after writing executable memory before executing it (code loading, later DMA of
/// instructions).
pub fn icache_invalidate_all() {
    // SAFETY: `ic iallu` invalidates all instruction cache entries to the point of unification;
    // the dsb/isb pair completes the operation before any instruction fetch relies on it.
    unsafe {
        asm!(
            "ic iallu",
            "dsb sy",
            "isb",
            options(nostack, preserves_flags),
        );
    }
}
