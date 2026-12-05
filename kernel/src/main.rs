// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! RavenBSD kernel binary entry point.

#![no_std]
#![no_main]

extern crate alloc;

mod arch;
#[cfg(target_arch = "x86_64")]
mod backtrace;
mod boot;
mod cmdline;
/// COM1 console input (x86-64 serial only).
#[cfg(target_arch = "x86_64")]
mod console;
/// FDT types under the path the shared `raven-bootinfo-fdt` source expects when it is compiled
/// into the kernel with `#[path]`.
#[cfg(target_arch = "aarch64")]
mod fdt {
    pub use crate::arch::aarch64::fdt::*;
}
mod driver;
mod event;
mod initfs;
mod ipc;
mod log;
mod memory;
mod metrics;
mod process;
mod sched;
#[cfg(target_arch = "x86_64")]
mod selftest;
mod sync;
mod syscall;
mod time;
mod usercopy;

// Force the `raven-mem` object code (including the exported C ABI symbols) into the link.
use raven_mem as _;

/// Print one boot-stage TSC delta (temporary S805 profiling).
#[cfg(target_arch = "x86_64")]
fn stage_tick(last: &mut u64, name: &str) {
    let now = arch::x86_64::tsc::read();
    kprintln!("S805-STAGE {name} {}", now.wrapping_sub(*last));
    *last = now;
}

/// Kernel entry point called by `_start` with the loader's `BootInfo` pointer in `rdi`.
///
/// # Safety
///
/// `boot` must be a valid HHDM virtual pointer to a loader-built `raven_bootinfo::BootInfo`.
#[cfg(target_arch = "x86_64")]
#[unsafe(no_mangle)]
pub extern "C" fn kmain(boot: *const raven_bootinfo::BootInfo) -> ! {
    arch::serial::init();
    let mut stage_last = arch::x86_64::tsc::read();
    stage_tick(&mut stage_last, "kmain-entry");

    let data = match boot::validate(boot) {
        Ok(data) => data,
        Err(error) => {
            kprintln!("kernel: error: {error}");
            boot::exit_qemu(0x11);
        }
    };
    {
        let initial_cmdline = cmdline::CmdLine::parse(data.cmdline);
        log::init(initial_cmdline.loglevel());
        log::set_test_exit(initial_cmdline.test_exit());
        // S35: a deterministic panic entry lets the qtest prove that the single live handler
        // (`log.rs`) reports the panic and halts/exits through the C5 protocol.
        if initial_cmdline.get("panic-test").is_some() {
            panic!("S35 deliberate panic");
        }
    }

    stage_tick(&mut stage_last, "handoff");
    // S05 installs the CPU tables before any exception can be reported.
    arch::gdt::init();
    arch::idt::init();
    stage_tick(&mut stage_last, "gdt-idt");

    if let Err(error) = memory::frame::init(data.info.hhdm_offset, data.memory_map) {
        kprintln!("kernel: error: {error}");
        boot::exit_qemu(0x11);
    }
    stage_tick(&mut stage_last, "frame-init");
    let boot_info = match memory::paging::init(&data) {
        Ok(boot_info) => boot_info,
        Err(error) => {
            kprintln!("kernel: error: {error}");
            boot::exit_qemu(0x11);
        }
    };
    stage_tick(&mut stage_last, "paging-init");
    if let Err(error) = memory::heap::init() {
        kprintln!("kernel: error: {error}");
        boot::exit_qemu(0x11);
    }
    stage_tick(&mut stage_last, "heap-init");
    initfs::init();
    stage_tick(&mut stage_last, "initfs-init");
    crate::driver::init();
    stage_tick(&mut stage_last, "driver-init");
    if let Err(error) = sched::init() {
        kprintln!("kernel: scheduler init failed: {error:?}");
        boot::exit_qemu(0x11);
    }
    stage_tick(&mut stage_last, "sched-init");

    arch::acpi::init();
    stage_tick(&mut stage_last, "acpi-init");
    arch::pic::remap_and_mask();
    stage_tick(&mut stage_last, "pic-remap");
    if let Err(error) = arch::apic::init_bsp() {
        kprintln!("kernel: error: {error:?}");
        boot::exit_qemu(0x11);
    }
    stage_tick(&mut stage_last, "apic-init");
    if let Err(error) = arch::ioapic::init() {
        kprintln!("ioapic: unavailable ({error})");
    }
    stage_tick(&mut stage_last, "ioapic-init");
    // S27: route COM1 receive before interrupts are enabled; falls back to tick polling.
    #[cfg(target_arch = "x86_64")]
    console::init();
    stage_tick(&mut stage_last, "console-init");
    if let Err(error) = arch::timer::init() {
        kprintln!("kernel: error: {error}");
        boot::exit_qemu(0x11);
    }
    stage_tick(&mut stage_last, "timer-init");
    arch::enable_interrupts();
    stage_tick(&mut stage_last, "smp-start");

    // `data` still points at loader memory that paging just reclaimed. Re-parse the command line
    // from the kernel-owned copy.
    let cmdline = cmdline::CmdLine::parse(memory::paging::cmdline());
    stage_tick(&mut stage_last, "cmdline-reparse");
    process::configure_gates(&cmdline);
    metrics::start(&cmdline);
    stage_tick(&mut stage_last, "metrics-start");
    if cmdline.get("selftest").is_some() {
        selftest::run(&cmdline);
    } else if process::init_available(&cmdline) {
        stage_tick(&mut stage_last, "process-init");
        let printable = boot::BootData {
            // SAFETY: paging published the copied BootInfo before the banner path.
            info: unsafe { *memory::paging::boot_info_ptr() },
            memory_map: memory::paging::memory_map(),
            cmdline: memory::paging::cmdline(),
        };
        stage_tick(&mut stage_last, "banner");
        boot::print_banner(&printable);
        if let Err(error) = process::start_init(&cmdline) {
            kprintln!("kernel: error: {error}");
            boot::exit_qemu(0x11);
        }
    }

    // `boot::run` re-validates the copied handoff, finds the frame allocator already initialised,
    // prints the S04 banner and exits through the test-exit port. It is reached for the legacy
    // no-initfs tests and after a self-test; a successful `/init` exit never returns here.
    boot::run(boot_info)
}
