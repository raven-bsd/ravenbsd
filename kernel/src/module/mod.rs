// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Memory preparation for boot-loaded kernel modules.

#[cfg(feature = "boot-modules")]
mod boot;
#[cfg(feature = "boot-modules")]
mod callout;
#[cfg(feature = "boot-modules")]
mod cpu;
#[cfg(feature = "boot-modules")]
mod deferred;
#[cfg(feature = "boot-modules")]
pub(crate) mod dtrace_device;
#[cfg(feature = "boot-modules")]
mod events;
#[cfg(feature = "boot-modules")]
pub(crate) mod exec_metadata;
#[cfg(feature = "boot-modules")]
pub(crate) mod kernel_memory;
#[cfg(feature = "boot-modules")]
mod kernel_stack;
#[cfg(feature = "boot-modules")]
pub(crate) mod process_hooks;
#[cfg(feature = "boot-modules")]
pub(crate) mod registers;
#[cfg(feature = "boot-modules")]
pub(crate) mod rendezvous;
#[cfg(feature = "boot-modules")]
mod runtime;
#[cfg(feature = "boot-modules")]
pub(crate) mod sched_probes;
#[cfg(feature = "boot-modules")]
mod selftest;
#[cfg(feature = "boot-modules")]
pub(crate) mod signals;
#[cfg(feature = "boot-modules")]
pub(crate) mod syscall_probes;
#[cfg(feature = "boot-modules")]
mod taskq;
#[cfg(feature = "boot-modules")]
pub(crate) mod vtime;
#[cfg(feature = "boot-modules")]
pub(crate) use boot::{BootModule, prepare, record_syscall_result};
#[cfg(feature = "boot-modules")]
pub(crate) use selftest::run as run_signed_selftest;

use raven_bootinfo::PhysRange;
use raven_rmm::{MapError, PageFlags, PageSize, PhysAddr, VirtAddr};

use crate::cmdline::CmdLine;
use crate::memory::{frame, paging};

#[cfg(target_arch = "aarch64")]
use raven_abi::layout::aarch64::{HHDM_BASE, KERNEL_IMAGE_BASE};
#[cfg(target_arch = "x86_64")]
use raven_abi::layout::x86_64::{HHDM_BASE, KERNEL_IMAGE_BASE};

// Keep module text within branch range of the kernel on both architectures.
const MODULE_BASE: u64 = KERNEL_IMAGE_BASE - (64 << 20);
const PAGE: u64 = frame::PAGE_SIZE;

/// Reserve the mapping fixture before building the kernel's direct map.
pub(crate) fn reserve_mapping_fixture(cmdline: &str) -> Result<Option<PhysRange>, MapError> {
    if CmdLine::parse(cmdline).get("selftest") != Some("module-mapping") {
        return Ok(None);
    }

    let physical = frame::alloc_frame().ok_or(MapError::OutOfFrames)?;
    Ok(Some(PhysRange {
        base: physical.0,
        len: PAGE,
    }))
}

/// Exercise staging, execution and teardown of a page outside the direct map.
///
/// The boot CPU runs this before enabling interrupts or starting other CPUs.
pub(crate) fn mapping_selftest(reserved: PhysRange) -> Result<(), MapError> {
    #[cfg(target_arch = "x86_64")]
    const RETURN_42: &[u8] = &[0xb8, 42, 0, 0, 0, 0xc3]; // mov eax, 42; ret
    #[cfg(target_arch = "aarch64")]
    const RETURN_42: &[u8] = &[0x40, 0x05, 0x80, 0x52, 0xc0, 0x03, 0x5f, 0xd6]; // mov w0, 42; ret

    let physical = PhysAddr(reserved.base);
    let direct = VirtAddr::new(HHDM_BASE)
        .and_then(|base| base.checked_add(reserved.base))
        .ok_or(MapError::NotCanonical)?;
    let code = VirtAddr::new(MODULE_BASE).ok_or(MapError::NotCanonical)?;
    paging::with_kernel_mapper(|mapper| {
        assert!(
            mapper.translate(direct).is_none(),
            "module direct-map alias"
        );
        mapper.map(code, physical, PageFlags::kernel_rw(), PageSize::Size4K)?;
        let (_, flags, _) = mapper.translate(code).ok_or(MapError::NotMapped)?;
        assert!(flags.is_writable() && !flags.is_executable() && !flags.is_user());

        // SAFETY: this is the only mapping of the reserved frame, writable and not executable.
        unsafe {
            let destination = code.data() as *mut u8;
            destination.write_bytes(0, PAGE as usize);
            destination.copy_from_nonoverlapping(RETURN_42.as_ptr(), RETURN_42.len());
        }

        #[cfg(target_arch = "aarch64")]
        // SAFETY: the complete code range is still mapped and readable.
        unsafe {
            crate::arch::mmu::dcache_clean_invalidate_range(code.data(), RETURN_42.len() as u64);
        }
        // Remove the writable translation before publishing the executable one.
        assert_eq!(mapper.unmap(code)?, physical);
        mapper.map(code, physical, PageFlags::kernel_rx(), PageSize::Size4K)?;
        #[cfg(target_arch = "aarch64")]
        crate::arch::mmu::icache_invalidate_all();

        let (mapped, flags, _) = mapper.translate(code).ok_or(MapError::NotMapped)?;
        assert_eq!(mapped, physical);
        assert!(flags.is_executable() && !flags.is_writable() && !flags.is_user());
        assert!(
            mapper.translate(direct).is_none(),
            "module direct-map alias"
        );

        // SAFETY: the RX mapping contains only the architecture's C-ABI return-42 fixture.
        let entry: extern "C" fn() -> u32 = unsafe { core::mem::transmute(code.data() as usize) };
        assert_eq!(entry(), 42);

        assert_eq!(mapper.unmap(code)?, physical);
        assert!(mapper.translate(code).is_none(), "stale module mapping");
        mapper.map(direct, physical, PageFlags::kernel_rw(), PageSize::Size4K)?;
        frame::free_frame(frame::PhysAddr(physical.0)).expect("return module fixture frame");
        Ok(())
    })??;

    crate::kprintln!("selftest: module W^X ok");
    Ok(())
}
