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
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use raven_rmm::arch::aarch64::{MAIR_EL1, tcr_el1};

use crate::memory::frame::PAGE_SIZE;
use crate::memory::protect_complete::AsidTable;
use crate::memory::root_lifecycle::RootBorrow;

/// Maximum CPUs whose current user root is tracked.
const MAX_CPUS: usize = 64;

/// Per-CPU published ASID, updated after the hardware TTBR0 installation while [`ASIDS`] is held.
static CURRENT_ASID: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// Generation-owned ASID ownership and root translation retirement interlock.
///
/// One interrupt-safe lock covers assignment, rollover invalidation, TTBR0 installation and
/// publication, plus root lease retirement and the completed all-ASID invalidation performed
/// before a root tree is released. Holding it across the hardware write removes the publication vs
/// installation window, so a rollover either observes the old installed ASID or the new
/// installed ASID, never a value transitioned before the hardware changed.
static ASIDS: crate::sync::IrqSpinLock<AsidTable> = crate::sync::IrqSpinLock::new(AsidTable::new());

/// Number of ASID generations started (diagnostics).
static ASID_ROLLOVERS: AtomicU64 = AtomicU64::new(0);

/// Root translation retirements and completed invalidations (diagnostics).
static USER_ROOT_RETIREMENTS: AtomicU64 = AtomicU64::new(0);
static USER_ROOT_RETIREMENT_INVALIDATIONS: AtomicU64 = AtomicU64::new(0);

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

/// Number of Arm user-root translation retirements performed by root destruction.
pub fn user_root_retirements() -> u64 {
    USER_ROOT_RETIREMENTS.load(Ordering::Acquire)
}

/// Number of completed Arm root-translation invalidations (counted after DSB/ISB completion).
pub fn user_root_retirement_invalidations() -> u64 {
    USER_ROOT_RETIREMENT_INVALIDATIONS.load(Ordering::Acquire)
}

fn publish_user_asid(cpu: usize, asid: u8) {
    if let Some(slot) = CURRENT_ASID.get(cpu) {
        slot.store(u64::from(asid), Ordering::Release);
    }
}

/// Snapshot the ASIDs currently installed on the online CPUs.
///
/// The caller holds [`ASIDS`] and every install publishes only after its TTBR0 write completes
/// under that same lock, so the snapshot always names the hardware-installed ASID (or the ASID
/// of a CPU that has not started its switch yet), never a publication/install gap.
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

/// Resolve the ASID for `root` and install it into TTBR0_EL1 while [`ASIDS`] is held.
///
/// The kernel's empty user root keeps ASID 0 and still participates in the interlock so a
/// rollover observes either its previous installed ASID or the new zero assignment. Every other
/// root gets one ASID for the whole generation: a CPU migrating to the root finds the existing
/// assignment, and a root that was not running at a rollover keeps its identity until the
/// rollover invalidation reclaims it.
///
/// The active snapshot, allocation, any rollover invalidation, the hardware TTBR0 write and its
/// `isb`, and the published ASID all happen under this one interlock. A rollover on another CPU
/// therefore sees either this CPU's previous installed ASID or the newly installed ASID; it can
/// never reclaim an ASID while the hardware still uses it, and cannot install a reclaimed ASID
/// before a root-retirement invalidation has completed.
fn install_ttbr0(root: u64, cpu: usize) -> u8 {
    let empty = crate::memory::paging::empty_user_root().map(|phys| phys.0 & 0x0000_FFFF_FFFF_F000);
    let mut table = ASIDS.lock();
    let asid = if root == 0 || Some(root) == empty {
        0
    } else {
        let active = active_asids();
        let assignment = table.assign(root, &active);
        if assignment.rolled {
            // Reclaiming an inactive ASID is safe only after every CPU dropped the old entries:
            // the broadcast runs while this lock is held, before any CPU can install a
            // reclaimed value.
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
        assignment.lease.asid
    };
    let ttbr0 = (u64::from(asid) << 48) | root;
    // SAFETY: TTBR0_EL1 is an EL1 register and the caller passes a root validated by the root
    // lifetime protocol. The barriers order the table publication and switch before the ASID
    // publication below.
    unsafe {
        asm!(
            "dsb ish",
            "msr ttbr0_el1, {}",
            "isb",
            in(reg) ttbr0,
            options(nostack, preserves_flags),
        );
    }
    publish_user_asid(cpu, asid);
    drop(table);
    asid
}

/// Return the ASID lease currently owned by `root`, without allocating one (diagnostic).
pub fn asid_for_root(root: u64) -> Option<u8> {
    let root = root & 0x0000_FFFF_FFFF_F000;
    if root == 0 {
        return None;
    }
    let table = ASIDS.lock();
    let lease = table.lease_of(root);
    drop(table);
    lease.map(|lease| lease.asid)
}

/// Diagnostic: true when `root` still owns `asid` in the current generation.
///
/// The ASID rollover proof calls this after installing a root and before switching away. The
/// lookup is read-only: unlike allocation it cannot rescue a reclaimed lease by handing the same
/// numeric ASID back.
pub fn asid_ownership_intact(root: u64, asid: u8) -> bool {
    let root = root & 0x0000_FFFF_FFFF_F000;
    if root == 0 {
        return asid == 0;
    }
    if asid == 0 {
        return false;
    }
    let table = ASIDS.lock();
    let intact = table.lease_of(root).is_some_and(|lease| lease.asid == asid);
    drop(table);
    intact
}

/// Retire a destroyed root's ASID lease and complete a broadcast all-ASID/global invalidation.
///
/// The caller must already have refused new activations and proven the root inactive (completed
/// switch-away, no CPU referencing the incarnation and no deferred lease). This function holds
/// [`ASIDS`] across lease removal and `tlbi vmalle1is` + DSB/ISB completion, so no CPU can
/// install a TTBR0 or roll over while the old context is being retired. `tlbi vmalle1is` is a
/// conservative policy: it invalidates every EL1 translation including cached intermediate-table
/// dependencies and all global entries, allowing every table frame and the root frame to return
/// to the allocator only after the completion barrier. A later root at the same physical address
/// receives a fresh assignment because its previous lease was removed.
pub fn retire_user_root(root: u64) -> Option<u8> {
    let root = root & 0x0000_FFFF_FFFF_F000;
    if root == 0 {
        return None;
    }
    let mut table = ASIDS.lock();
    let retired = table.retire_root_with_invalidation(root, |_| {
        tlb_flush_all();
        USER_ROOT_RETIREMENT_INVALIDATIONS.fetch_add(1, Ordering::AcqRel);
    });
    USER_ROOT_RETIREMENTS.fetch_add(1, Ordering::AcqRel);
    drop(table);
    root_retire_pause_point();
    retired.map(|lease| lease.asid)
}

static RETIRE_PAUSE_ARMED: AtomicBool = AtomicBool::new(false);
static RETIRE_PAUSE_REACHED: AtomicBool = AtomicBool::new(false);
static RETIRE_PAUSE_RELEASE: AtomicBool = AtomicBool::new(false);

/// Arm one deterministic pause after a root-retirement invalidation completed and before the
/// caller may detach or release its old table frames (test fixture only).
pub fn arm_retire_pause() {
    RETIRE_PAUSE_REACHED.store(false, Ordering::SeqCst);
    RETIRE_PAUSE_RELEASE.store(false, Ordering::SeqCst);
    RETIRE_PAUSE_ARMED.store(true, Ordering::SeqCst);
}

/// True when the armed post-invalidation retirement pause was reached.
pub fn retire_pause_reached() -> bool {
    RETIRE_PAUSE_REACHED.load(Ordering::Acquire)
}

/// Release the armed post-invalidation retirement pause.
pub fn release_retire_pause() {
    RETIRE_PAUSE_RELEASE.store(true, Ordering::SeqCst);
}

/// Disarm the post-invalidation retirement pause.
pub fn disarm_retire_pause() {
    RETIRE_PAUSE_ARMED.store(false, Ordering::SeqCst);
    RETIRE_PAUSE_RELEASE.store(true, Ordering::SeqCst);
    RETIRE_PAUSE_REACHED.store(false, Ordering::SeqCst);
}

fn root_retire_pause_point() {
    if !RETIRE_PAUSE_ARMED.swap(false, Ordering::AcqRel) {
        return;
    }
    RETIRE_PAUSE_REACHED.store(true, Ordering::Release);
    while !RETIRE_PAUSE_RELEASE.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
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
    switch_ttbr0_with_borrow(root, incarnation, None)
}

/// Switch TTBR0 for an already-admitted temporary root borrower.
///
/// The borrow witness permits installation/restoration while a deferred retirement marker is
/// pending; unrelated activations remain refused by the normal admission path.
pub(crate) fn switch_ttbr0_borrowed(
    root: u64,
    incarnation: crate::memory::root_lifecycle::RootIncarnation,
    _requested_asid: u16,
    borrow: &RootBorrow<'_>,
) -> bool {
    switch_ttbr0_with_borrow(root, incarnation, Some(borrow))
}

fn switch_ttbr0_with_borrow(
    root: u64,
    incarnation: crate::memory::root_lifecycle::RootIncarnation,
    borrow: Option<&RootBorrow<'_>>,
) -> bool {
    let root = root & 0x0000_FFFF_FFFF_F000;
    let cpu = crate::arch::percpu::this_cpu();
    let admitted =
        match borrow {
            Some(borrow) => crate::memory::root_lifecycle::ROOT_LIFECYCLE
                .begin_borrowed_activation(cpu, root, incarnation, borrow),
            None => crate::memory::root_lifecycle::ROOT_LIFECYCLE.begin_activation(
                cpu,
                root,
                incarnation,
            ),
        };
    let Ok(activation) = admitted else {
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
    crate::memory::root_lifecycle::switch_pause(
        crate::memory::root_lifecycle::SwitchStage::BeforeFinalSync,
        cpu,
    );
    SWITCHES.fetch_add(1, Ordering::Relaxed);
    // Assignment, rollover invalidation, the hardware TTBR0 write and ASID publication are one
    // critical section. Current-root publication remains deferred until complete_activation
    // after the final synchronization.
    let _asid = install_ttbr0(root, cpu);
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
