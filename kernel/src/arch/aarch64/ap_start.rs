// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! aarch64 application-processor bring-up.
//!
//! PSCI and the Pi 4 firmware's spin table start secondary CPUs at a physical
//! entry point with the MMU off. The stub below installs the kernel roots,
//! enables the MMU while its own code page is identity-mapped by a dedicated TTBR0 root, then
//! branches to the high-half [`ap_entry`].
//!
//! The identity root is built once on the BSP before the first release and only maps the 2 MiB
//! block containing the stub. `ap_entry` immediately installs the shared empty user root, so the
//! low identity mapping never survives into a user address space.

use core::sync::atomic::{AtomicBool, Ordering};

use raven_rmm::{Mapper, PageFlags, PageSize, PhysAddr, VirtAddr};

use crate::kprintln;
use crate::memory::{frame, paging};
use crate::sched;
use crate::time;

use super::{gic, percpu, psci};

/// Maximum secondary CPUs.
pub const MAX_CPUS: usize = 64;
/// How long the boot processor waits for one accepted `CPU_ON` to reach `mark_online`.
///
/// S200 established the same shape on x86-64 from the NetBSD donor (`cpu_boot_secondary`): one
/// start request and one bounded wait, never a repeated start sequence. The aarch64 donor
/// (`sys/arch/arm/arm/cpu_subr.c::cpu_boot_secondary_processors`) does not give up at all; the
/// bound here is a diagnostic that only trips on a genuinely stalled AP. The measured worst case
/// on this tree is far below it (see the `started after` line and the S210a report).
pub const AP_START_WAIT_NS: u64 = 1_000_000_000;
/// A start slower than this is reported so a loaded host is visible in the serial evidence.
pub const AP_START_SLOW_NS: u64 = 100_000_000;
/// Per-CPU bring-up stack.
const STACK_SIZE: usize = 16 * 1024;
/// Mailbox slots: kernel root, empty user root, identity root, MAIR, TCR, `ap_entry`.
const MAIL_ROOT: usize = 0;
const MAIL_USER_ROOT: usize = 1;
const MAIL_IDENTITY: usize = 2;
const MAIL_MAIR: usize = 3;
const MAIL_TCR: usize = 4;
const MAIL_ENTRY: usize = 5;

/// Values the secondary stub reads before the MMU is on.
#[unsafe(no_mangle)]
static mut AP_MAILBOX: [u64; 6] = [0; 6];

/// Per-CPU bring-up stacks, addressed physically by the stub and virtually after the switch.
#[unsafe(no_mangle)]
#[allow(dead_code)] // Address-only: the assembly names the symbol.
static mut AP_STACKS: [[u8; STACK_SIZE]; MAX_CPUS] = [[0; STACK_SIZE]; MAX_CPUS];

static STARTED: AtomicBool = AtomicBool::new(false);

core::arch::global_asm!(
    r#"
    .section .text

    /* x0 = logical CPU index, from PSCI or the Pi spin-table entry.
     *
     * The physical code page is identity-mapped by AP_MAILBOX[MAIL_IDENTITY]; the high-half
     * kernel root is TTBR1. After the MMU is on, SP is moved to the high-half stack and the
     * high-half ap_entry is entered. No stack access occurs between the MMU enable and the SP
     * switch.
     */
    .p2align 8
    .global secondary_start
    .type secondary_start, %function
secondary_start:
    msr daifset, #0xf
    msr spsel, #1
    mov x19, x0

    /* x10 = virtual - physical offset. `adr` gives the physical address of this label with the
     * MMU off; the adjacent literal holds the link-time virtual address. This handles any loader
     * load address instead of assuming the linker's AT() offset. */
    adr x10, secondary_start
    ldr x9, .Lself_virt
    sub x10, x9, x10

    /* SP = aligned top of this CPU's physical startup stack. */
    ldr x9, .Lap_stacks
    sub x9, x9, x10
    mov x11, #16384
    madd x9, x19, x11, x9
    add x9, x9, x11
    and sp, x9, #-16

    /* Mailbox physical address. */
    ldr x12, .Lap_mailbox
    sub x12, x12, x10

    ldr x1, [x12, #0]   /* kernel TTBR1 root */
    ldr x2, [x12, #8]   /* empty user root (not used until ap_entry) */
    ldr x3, [x12, #16]  /* identity root for this code page */
    ldr x4, [x12, #24]  /* MAIR_EL1 */
    ldr x5, [x12, #32]  /* TCR_EL1 */
    ldr x7, [x12, #40]  /* ap_entry high-half address */

    msr mair_el1, x4
    msr tcr_el1, x5
    msr ttbr0_el1, x3
    msr ttbr1_el1, x1
    dsb sy
    tlbi vmalle1
    dsb sy
    isb

    /* MMU on, caches on. The next fetch is the identity-mapped physical page. */
    mrs x6, sctlr_el1
    orr x6, x6, #1
    orr x6, x6, #(1 << 2)
    orr x6, x6, #(1 << 12)
    msr sctlr_el1, x6
    isb

    /* Now use the high-half stack and vector table. */
    add sp, sp, x10
    ldr x8, .Lvectors
    msr vbar_el1, x8
    isb
    br x7
    /* With stage 1 off, literal loads must be naturally aligned. */
    .p2align 3
.Lself_virt:
    .quad secondary_start
.Lap_stacks:
    .quad AP_STACKS
.Lap_mailbox:
    .quad AP_MAILBOX
.Lvectors:
    .quad __exception_vectors
    .size secondary_start, . - secondary_start
"#
);

#[cfg(raven_pi4)]
core::arch::global_asm!(
    r#"
    .section .text
    .global pi4_secondary_start
    .type pi4_secondary_start, %function
pi4_secondary_start:
    msr daifset, #0xf
    mrs x0, mpidr_el1
    and x0, x0, #0xff
    cbz x0, .Lpi_ap_park
    cmp x0, #4
    b.hs .Lpi_ap_park

    mrs x9, currentel
    cmp x9, #4
    b.eq secondary_start
    cmp x9, #8
    b.ne .Lpi_ap_park

    /* A spin table supplies no PSCI context and can enter at EL2. */
    mov x10, #1
    lsl x10, x10, #31
    msr hcr_el2, x10
    mov x10, #0x32ff
    msr cptr_el2, x10
    mov x10, #3
    msr cnthctl_el2, x10
    msr cntvoff_el2, xzr
    /* AArch64 EL1, MMU and caches off until secondary_start installs the roots. */
    movz x10, #0x0800
    movk x10, #0x30d0, lsl #16
    msr sctlr_el1, x10
    mov x10, #0x3c5
    msr spsr_el2, x10
    adr x10, .Lpi_ap_el1
    msr elr_el2, x10
    isb
    eret
.Lpi_ap_el1:
    b secondary_start
.Lpi_ap_park:
    wfe
    b .Lpi_ap_park
    .size pi4_secondary_start, . - pi4_secondary_start
"#
);

unsafe extern "C" {
    fn secondary_start();
    #[cfg(raven_pi4)]
    fn pi4_secondary_start();
}

fn write_mailbox(index: usize, value: u64) {
    // SAFETY: only the BSP writes the mailbox, before it releases any AP.
    unsafe {
        let slot = core::ptr::addr_of_mut!(AP_MAILBOX).cast::<u64>().add(index);
        core::ptr::write_volatile(slot, value);
    }
}

fn read_mailbox(index: usize) -> u64 {
    // SAFETY: `ap_entry` runs after the BSP published every slot and the
    // mailbox remains immutable for the remainder of boot.
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(AP_MAILBOX).cast::<u64>().add(index)) }
}

/// Build the low identity root for the stub's physical code page.
fn identity_root(stub_phys: u64) -> Option<u64> {
    let root = frame::alloc_zeroed_frame()?;
    let mut allocator = paging::KernelFrameAllocator;
    let memory = paging::KernelPhysMemory;
    let mut tlb = paging::KernelTlb;
    let mut mapper: paging::KernelMapper<'_> =
        Mapper::with_encoding(PhysAddr(root.0), &mut allocator, &memory, &mut tlb).ok()?;
    let block = stub_phys & !(0x20_0000 - 1);
    let virt = VirtAddr::new(block)?;
    mapper
        .map(
            virt,
            PhysAddr(block),
            PageFlags::kernel_rx(),
            PageSize::Size2M,
        )
        .ok()?;
    Some(root.0)
}

/// Start every secondary CPU the firmware exposes. Returns the number online, at least one.
pub fn bring_up() -> usize {
    if STARTED.swap(true, Ordering::AcqRel) {
        return crate::sched::smp::online_cpus();
    }
    percpu::install(0);
    percpu::mark_online(0);
    #[cfg(raven_pi4)]
    let spin_table = match pi4_release_words() {
        Ok(slots) => Some(slots),
        Err(error) => {
            kprintln!("smp: Pi 4 spin table: {error}");
            return 1;
        }
    };
    #[cfg(not(raven_pi4))]
    let spin_table: Option<[Option<u64>; 4]> = None;
    if spin_table.is_some_and(|slots| slots.iter().all(Option::is_none)) {
        kprintln!("smp: no spin-table secondaries declared");
        return 1;
    }
    let Some(stub_phys) = prepare_mailbox() else {
        kprintln!("smp: cannot prepare secondary page tables");
        return 1;
    };

    let mut online = 1usize;
    for cpu in 1..spin_table.as_ref().map_or(MAX_CPUS, |slots| slots.len()) {
        let word = spin_table
            .as_ref()
            .and_then(|slots| slots.get(cpu))
            .copied()
            .flatten();
        if spin_table.is_some() && word.is_none() {
            break; // The scheduler publishes CPU slots as a dense prefix.
        }
        let Ok(idle) = sched::new_ap_idle() else {
            kprintln!("smp: cannot allocate idle thread for cpu {cpu}");
            break;
        };
        if let Err(error) = sched::init_cpu(cpu, idle) {
            kprintln!("smp: cannot initialize scheduler on cpu {cpu}: {error:?}");
            break;
        }
        if let Some(word) = word {
            #[cfg(raven_pi4)]
            release_pi4_cpu(word);
            #[cfg(not(raven_pi4))]
            let _ = word;
        } else if psci::cpu_on(cpu as u64, stub_phys, cpu as u64).is_err() {
            break;
        }
        let started = time::now_ns();
        let deadline = started.saturating_add(AP_START_WAIT_NS);
        while !percpu::is_online(cpu) {
            if time::now_ns() > deadline {
                break;
            }
            core::hint::spin_loop();
        }
        let waited = time::now_ns().saturating_sub(started);
        if !percpu::is_online(cpu) {
            if word.is_some() {
                // Firmware can still release this core after the timeout. A
                // running kernel must not omit it from the online topology.
                panic!("smp: Pi 4 cpu {cpu} did not acknowledge start");
            }
            kprintln!(
                "smp: cpu {cpu} did not start after {} ms",
                waited / 1_000_000
            );
            break;
        }
        if waited >= AP_START_SLOW_NS {
            kprintln!("smp: cpu {cpu} started after {} ms", waited / 1_000_000);
        }
        online = cpu.saturating_add(1);
    }
    kprintln!("smp: {online} cpus online");
    online
}

fn kernel_physical(address: u64) -> u64 {
    // SAFETY: paging published the copied BootInfo before the scheduler/AP bring-up.
    let boot = unsafe { &*paging::boot_info_ptr() };
    let offset = boot.kernel_virt_base.wrapping_sub(boot.kernel_phys_base);
    address.wrapping_sub(offset)
}

fn prepare_mailbox() -> Option<u64> {
    let root = paging::kernel_root()?;
    let user_root = paging::empty_user_root()?;
    let stub_phys = kernel_physical(secondary_start as *const () as usize as u64);
    let identity = identity_root(stub_phys)?;
    write_mailbox(MAIL_ROOT, root.0);
    write_mailbox(MAIL_USER_ROOT, user_root.0);
    write_mailbox(MAIL_IDENTITY, identity);
    write_mailbox(MAIL_MAIR, raven_rmm::arch::aarch64::MAIR_EL1);
    write_mailbox(
        MAIL_TCR,
        raven_rmm::arch::aarch64::tcr_el1(crate::arch::mmu::physical_bits()),
    );
    write_mailbox(MAIL_ENTRY, ap_entry as *const () as usize as u64);
    // SAFETY: the mailbox is in the mapped kernel data segment. Release can
    // start a CPU with its caches off, so publish these bytes to PoC first.
    unsafe {
        crate::arch::mmu::dcache_clean_range(
            core::ptr::addr_of!(AP_MAILBOX) as u64,
            core::mem::size_of::<[u64; 6]>() as u64,
        );
    }
    Some(stub_phys)
}

#[cfg(raven_pi4)]
fn pi4_release_words() -> Result<[Option<u64>; 4], &'static str> {
    use raven_bootinfo::MemoryKind;

    // SAFETY: paging published the copied BootInfo before AP bring-up.
    let info = unsafe { &*paging::boot_info_ptr() };
    let tree = super::fdt::dtb(info.dtb.base, info.dtb.len).ok_or("missing device tree")?;
    let slots = super::fdt::pi4_spin_table(&tree).map_err(|_| "invalid release slots")?;
    for word in slots.iter().flatten().copied() {
        let end = word.saturating_add(8);
        let reserved = paging::memory_map().iter().any(|region| {
            region.kind() == Some(MemoryKind::Reserved)
                && region.base <= word
                && end <= region.base.saturating_add(region.len)
        });
        if !reserved || (word < info.dtb.base.saturating_add(info.dtb.len) && info.dtb.base < end) {
            return Err("release word outside mapped firmware reservation");
        }
    }
    Ok(slots)
}

#[cfg(raven_pi4)]
fn release_pi4_cpu(word: u64) {
    let entry = kernel_physical(pi4_secondary_start as *const () as usize as u64);
    let address = crate::arch::HHDM_BASE.wrapping_add(word);
    // SAFETY: discovery checked that the aligned firmware word is in the
    // reserved direct map. Clean it to PoC for the firmware's MMU-off load;
    // the clean helper completes with DSB before waking the core.
    unsafe {
        core::ptr::write_volatile(address as *mut u64, entry.to_le());
        crate::arch::mmu::dcache_clean_range(address, 8);
        core::arch::asm!("sev", options(nostack, preserves_flags));
    }
}

/// High-half secondary entry called by the stub.
#[unsafe(no_mangle)]
extern "C" fn ap_entry(cpu: u64) -> ! {
    let cpu = usize::try_from(cpu).unwrap_or(0);
    percpu::install(cpu);
    if gic::init_cpu().is_err() {
        crate::arch::halt();
    }
    // The BSP published the empty user root before releasing this CPU.
    let Some(empty_incarnation) = crate::memory::paging::empty_user_root_incarnation() else {
        crate::arch::halt();
    };
    if !crate::arch::mmu::switch_ttbr0(read_mailbox(MAIL_USER_ROOT), empty_incarnation, 0) {
        crate::arch::halt();
    }
    let timer_irq = crate::arch::aarch64::irq::timer_irq();
    if timer_irq == 0
        || gic::set_priority(timer_irq, gic::PRIORITY).is_err()
        || gic::enable(timer_irq).is_err()
    {
        crate::arch::halt();
    }
    crate::arch::aarch64::timer::rearm();
    // `ap_main` publishes the idle thread, marks the CPU online and enables interrupts after the
    // per-CPU scheduler slot is the current context.
    sched::ap_main(cpu)
}
