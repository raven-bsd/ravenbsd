// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! aarch64 early-boot `kmain`: validate the handoff, build the kernel's own page tables and heap,
//! bring up the GICv2 and the generic timer, run the requested self-test and exit with the test
//! status.
//!
//! The device tree is parsed before paging reclaims loader memory; the resulting platform
//! addresses are plain values, so the later GIC/timer bring-up does not touch loader frames.
//! After the self-tests, `/init` is loaded from the initfs and entered at EL0.

use raven_bootinfo::BootInfo;

use crate::arch::aarch64::boottime::StageTimer;
use crate::arch::aarch64::{fdt, gic, irq, timer};
use crate::cmdline::CmdLine;
use crate::{boot, kprintln, log, memory, sync, time};

macro_rules! pi4_cp {
    ($tag:literal) => {
        #[cfg(raven_pi4)]
        crate::arch::aarch64::serial::pi4_checkpoint($tag);
    };
}

/// Kernel entry point called by `_start` with the loader's `BootInfo` pointer in `x0`.
///
/// # Safety
///
/// `boot` must be a valid HHDM virtual pointer to a loader-built `raven_bootinfo::BootInfo`.
#[unsafe(no_mangle)]
pub extern "C" fn kmain(boot: *const BootInfo) -> ! {
    let entry = timer::read_counter();
    crate::arch::serial::init();
    // HDMI1: start the HDMI display console before the first banner line. It fails closed to
    // UART-only when the mailbox or the firmware property response is unavailable.
    #[cfg(raven_pi4)]
    crate::arch::aarch64::fb::init();

    let data = match boot::validate(boot) {
        Ok(data) => data,
        Err(error) => {
            kprintln!("kernel: error: {error}");
            boot::exit_qemu(0x11);
        }
    };
    // The DTB lives in loader-owned memory that paging reclaims, so read it now.
    let platform = fdt::platform(data.info.dtb.base, data.info.dtb.len);
    kprintln!(
        "platform: gicd=0x{:x} gicc=0x{:x} timer={} uart=0x{:x} gic={} uart={}",
        platform.gicd,
        platform.gicc,
        platform.timer_ppi,
        platform.uart,
        if platform.gic_from_dtb {
            "dtb"
        } else {
            "fallback"
        },
        if platform.uart_from_dtb {
            "dtb"
        } else {
            "fallback"
        }
    );
    if platform.is_raspberry_pi() && platform.fallback {
        kprintln!("platform: Pi 4 fallback for a missing device-tree node");
    }
    let boottime = {
        let initial_cmdline = CmdLine::parse(data.cmdline);
        log::configure(&initial_cmdline);
        log::init(initial_cmdline.loglevel());
        log::set_test_exit(initial_cmdline.test_exit());
        initial_cmdline.flag("boottime")
    };
    let mut stages = StageTimer::new(boottime, entry);
    // Entry, DTB parse and command-line parse, up to the point where the flag is known.
    stages.mark("entry");

    if let Err(error) = memory::frame::init(data.info.hhdm_offset, data.memory_map) {
        kprintln!("kernel: error: {error}");
        boot::exit_qemu(0x11);
    }
    pi4_cp!(b"P4-K0 frame-init-returned");
    stages.mark("frame");
    pi4_cp!(b"P4-K1 paging-init-enter");
    let boot_info = match memory::paging::init(&data) {
        Ok(boot_info) => boot_info,
        Err(error) => {
            pi4_cp!(b"P4-K1E paging-init-error");
            kprintln!("kernel: error: {error}");
            boot::exit_qemu(0x11);
        }
    };
    pi4_cp!(b"P4-K2 paging-init-returned");
    stages.mark("paging");
    pi4_cp!(b"P4-K3 heap-init-enter");
    if let Err(error) = memory::heap::init() {
        pi4_cp!(b"P4-K3E heap-init-error");
        kprintln!("kernel: error: {error}");
        boot::exit_qemu(0x11);
    }
    pi4_cp!(b"P4-K4 heap-init-done");
    stages.mark("heap");
    // The Pi device windows are mapped only after the kernel's own tables and MMIO window exist.
    #[cfg(raven_pi4)]
    {
        pi4_cp!(b"P4-K5 map-platform-devices-enter");
        crate::arch::aarch64::pi4::map_platform_devices();
        pi4_cp!(b"P4-K6 map-platform-devices-done");
    }
    pi4_cp!(b"P4-K7 driver-init-enter");
    crate::driver::init_aarch64(platform.gicd, platform.gicc, platform.uart);
    pi4_cp!(b"P4-K8 driver-init-done");
    stages.mark("driver");
    pi4_cp!(b"P4-K9 initfs-init-enter");
    crate::initfs::init();
    pi4_cp!(b"P4-K10 initfs-init-done");
    stages.mark("initfs");
    pi4_cp!(b"P4-K11 sched-init-enter");
    if let Err(error) = crate::sched::init() {
        pi4_cp!(b"P4-K11E sched-init-error");
        kprintln!("kernel: scheduler init failed: {error:?}");
        boot::exit_qemu(0x11);
    }
    pi4_cp!(b"P4-K12 sched-init-done");
    stages.mark("sched");

    // GICv2 and the generic timer. The frames are mapped through the uncached MMIO window.
    pi4_cp!(b"P4-K13 gic-init-enter");
    if let Err(error) = gic::init(platform.gicd, platform.gicc) {
        pi4_cp!(b"P4-K13E gic-init-error");
        kprintln!("kernel: error: {error}");
        boot::exit_qemu(0x11);
    }
    pi4_cp!(b"P4-K14 gic-init-done");
    stages.mark("gic");
    // K166: route the PL011 receive line before interrupts are enabled, so DEBUG_READ and
    // consd's UART reader can receive login input on aarch64.
    pi4_cp!(b"P4-K15 console-init-enter");
    match fdt::uart_irq(&platform) {
        Some(uart_irq) => crate::arch::aarch64::console::init(uart_irq),
        None => kprintln!("console: no PL011 interrupt id; DEBUG_READ stays empty"),
    }
    pi4_cp!(b"P4-K16 console-init-done");
    stages.mark("console");
    pi4_cp!(b"P4-K17 timer-init-enter");
    let frequency = match timer::init(platform.timer_ppi) {
        Ok(frequency) => frequency,
        Err(error) => {
            pi4_cp!(b"P4-K17E timer-init-error");
            kprintln!("kernel: error: {error}");
            boot::exit_qemu(0x11);
        }
    };
    pi4_cp!(b"P4-K18 irq-set-time-init");
    irq::set_timer(platform.timer_ppi);
    time::init(frequency, timer::read_counter());
    pi4_cp!(b"P4-K19 gic-enable-enter");
    if let Err(error) = gic::enable(platform.timer_ppi) {
        pi4_cp!(b"P4-K19E gic-enable-error");
        kprintln!("kernel: error: {error}");
        boot::exit_qemu(0x11);
    }
    pi4_cp!(b"P4-K20 gic-enable-done");
    stages.mark("timer");
    // Start the application processors after the GIC, timer and scheduler are ready. The BSP
    // keeps interrupts masked until the APs have published their online state.
    pi4_cp!(b"P4-K21 smp-platform-init-enter");
    crate::sched::smp::platform_init();
    pi4_cp!(b"P4-K22 smp-platform-init-done");
    stages.mark("smp");
    kprintln!("time: generic timer {} MHz", frequency / 1_000_000);
    kprintln!("timer: {} Hz", timer::HZ);

    // SAFETY: the vector table was installed in `_start`, and the GIC and timer are configured.
    pi4_cp!(b"P4-K23 enable-interrupts-enter");
    unsafe {
        sync::enable_interrupts();
    }
    pi4_cp!(b"P4-K24 enable-interrupts-done");

    // `data` still points at loader memory that paging just reclaimed. Re-parse the command
    // line from the kernel-owned copy.
    pi4_cp!(b"P4-K25 parse-cmdline-enter");
    let cmdline = CmdLine::parse(memory::paging::cmdline());
    pi4_cp!(b"P4-K26 parse-cmdline-done");
    if cmdline.get("selftest").is_some() {
        crate::arch::aarch64::selftest::run(&cmdline);
    } else if crate::process::init_available(&cmdline) {
        let printable = boot::BootData {
            // SAFETY: paging published the copied BootInfo before the banner path.
            info: unsafe { *memory::paging::boot_info_ptr() },
            memory_map: memory::paging::memory_map(),
            cmdline: memory::paging::cmdline(),
        };
        if let Some(model) = platform.board_model() {
            kprintln!("board: {model}");
        }
        pi4_cp!(b"P4-K27 print-banner-enter");
        boot::print_banner(&printable);
        pi4_cp!(b"P4-K28 print-banner-done");
        stages.mark("banner");
        pi4_cp!(b"P4-K29 dtrace-boot-capture-enter");
        crate::syscall::dtrace::boot_capture();
        pi4_cp!(b"P4-K30 dtrace-boot-capture-done");
        pi4_cp!(b"P4-K31 start-init-enter");
        if let Err(error) = crate::process::start_init(&cmdline) {
            pi4_cp!(b"P4-K31E start-init-error");
            kprintln!("kernel: error: {error}");
            boot::exit_qemu(0x11);
        }
        pi4_cp!(b"P4-K32 start-init-done");
    }

    // `boot::run` re-validates the copied handoff, finds the frame allocator already
    // initialised, prints the C4 banner and exits through the test-exit protocol. A successful
    // `/init` exit never returns here.
    pi4_cp!(b"P4-K33 boot-run-enter");
    boot::run(boot_info)
}
