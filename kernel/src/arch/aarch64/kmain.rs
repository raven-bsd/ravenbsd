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

    #[cfg(raven_pi4)]
    let direct_map = match crate::arch::aarch64::pi4::early_direct_map() {
        Some((base, end)) => memory::frame::DirectMap::new(base, end),
        None => {
            kprintln!("kernel: error: missing early direct-map window");
            boot::exit_qemu(0x11);
        }
    };
    #[cfg(not(raven_pi4))]
    let direct_map = memory::frame::DirectMap::new(0, memory::frame::DIRECT_MAP_PHYSICAL_LIMIT);
    if let Err(error) =
        memory::frame::init_in_direct_map(data.info.hhdm_offset, data.memory_map, direct_map)
    {
        kprintln!("kernel: error: {error}");
        boot::exit_qemu(0x11);
    }
    stages.mark("frame");
    #[cfg(feature = "boot-modules")]
    let boot_module = crate::module::prepare(&data);
    #[cfg(feature = "boot-modules")]
    let module_range = boot_module.as_ref().map(crate::module::BootModule::range);
    #[cfg(not(feature = "boot-modules"))]
    let module_range = None;
    let boot_info = match memory::paging::init(&data, module_range) {
        Ok(boot_info) => boot_info,
        Err(error) => {
            kprintln!("kernel: error: {error}");
            boot::exit_qemu(0x11);
        }
    };
    stages.mark("paging");
    if let Err(error) = memory::heap::init() {
        kprintln!("kernel: error: {error}");
        boot::exit_qemu(0x11);
    }
    stages.mark("heap");
    // The Pi device windows are mapped only after the kernel's own tables and MMIO window exist.
    #[cfg(raven_pi4)]
    {
        crate::arch::aarch64::pi4::map_platform_devices();
    }
    crate::driver::init_aarch64(platform.gicd, platform.gicc, platform.uart);
    stages.mark("driver");
    crate::initfs::init();
    stages.mark("initfs");
    if let Err(error) = crate::sched::init() {
        kprintln!("kernel: scheduler init failed: {error:?}");
        boot::exit_qemu(0x11);
    }
    stages.mark("sched");

    // GICv2 and the generic timer. The frames are mapped through the uncached MMIO window.
    if let Err(error) = gic::init(platform.gicd, platform.gicc) {
        kprintln!("kernel: error: {error}");
        boot::exit_qemu(0x11);
    }
    stages.mark("gic");
    // K166: route the PL011 receive line before interrupts are enabled, so DEBUG_READ and
    // consd's UART reader can receive login input on aarch64.
    match fdt::uart_irq(&platform) {
        Some(uart_irq) => crate::arch::aarch64::console::init(uart_irq),
        None => kprintln!("console: no PL011 interrupt id; DEBUG_READ stays empty"),
    }
    stages.mark("console");
    let frequency = match timer::init(platform.timer_ppi) {
        Ok(frequency) => frequency,
        Err(error) => {
            kprintln!("kernel: error: {error}");
            boot::exit_qemu(0x11);
        }
    };
    irq::set_timer(platform.timer_ppi);
    time::init(frequency, timer::read_counter());
    // Like NetBSD's todr_set_systime, use a known filesystem epoch as the
    // initial estimate on a board without an RTC. SNTP corrects it after boot.
    #[cfg(raven_pi4)]
    if let Some(seconds) = crate::initfs::image_epoch().filter(|s| *s >= 946_684_800)
        && let Some(nanos) = seconds.checked_mul(1_000_000_000)
    {
        time::set_realtime_ns(nanos);
        kprintln!("rtc: unavailable; wall clock seeded from image epoch {seconds}s");
    }
    if let Err(error) = gic::enable(platform.timer_ppi) {
        kprintln!("kernel: error: {error}");
        boot::exit_qemu(0x11);
    }
    stages.mark("timer");
    // The BSP keeps interrupts masked until the APs have published their
    // online state. Module initialization sees the completed topology.
    crate::sched::smp::platform_init();
    stages.mark("smp");
    #[cfg(feature = "boot-modules")]
    if let Some(module) = boot_module {
        module.start(CmdLine::parse(memory::paging::cmdline()));
        stages.mark("module");
    }
    #[cfg(raven_pi4)]
    if let Err(error) = log::start_boot_workers() {
        // Panic uses the direct recovery UART, not an unstarted consumer.
        panic!("boot console: cannot start workers: {error:?}");
    }
    kprintln!("time: generic timer {} MHz", frequency / 1_000_000);
    kprintln!("timer: {} Hz", timer::HZ);

    // SAFETY: the vector table was installed in `_start`, and the GIC and timer are configured.
    unsafe {
        sync::enable_interrupts();
    }

    // `data` still points at loader memory that paging just reclaimed. Re-parse the command
    // line from the kernel-owned copy.
    let cmdline = CmdLine::parse(memory::paging::cmdline());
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
        boot::print_banner(&printable);
        stages.mark("banner");
        crate::syscall::dtrace::boot_capture();
        if let Err(error) = crate::process::start_init(&cmdline) {
            kprintln!("kernel: error: {error}");
            boot::exit_qemu(0x11);
        }
    }

    // `boot::run` re-validates the copied handoff, finds the frame allocator already
    // initialised, prints the C4 banner and exits through the test-exit protocol. A successful
    // `/init` exit never returns here.
    boot::run(boot_info)
}
