// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure assembly of the `raven_bootinfo::BootInfo` handed to the kernel.

use crate::layout::HHDM_BASE;
use raven_bootinfo::{
    BOOTINFO_MAGIC, BOOTINFO_VERSION, BootInfo, Framebuffer, PhysRange, arch, flags,
};

/// Architecture id written into `BootInfo`.
#[cfg(target_arch = "x86_64")]
const BOOT_ARCH: u32 = arch::X86_64;
/// Architecture id written into `BootInfo`.
#[cfg(target_arch = "aarch64")]
const BOOT_ARCH: u32 = arch::AARCH64;

/// The values gathered before and after `ExitBootServices`.
#[derive(Clone, Copy, Debug)]
pub struct BootInfoParts {
    /// Physical address of the loaded kernel image.
    pub kernel_phys_base: u64,
    /// Virtual base of the loaded kernel image.
    pub kernel_virt_base: u64,
    /// Page-rounded kernel image size.
    pub kernel_size: u64,
    /// Physical address of the converted `MemoryRegion` array.
    pub memory_map_base: u64,
    /// Number of entries in the converted memory map.
    pub memory_map_len: u64,
    /// Copied initfs image.
    pub initfs: PhysRange,
    /// Copied kernel command line.
    pub cmdline: PhysRange,
    /// Flattened device tree supplied by firmware, or an empty range.
    pub dtb: PhysRange,
    /// Physical address of the ACPI RSDP, or 0.
    pub acpi_rsdp: u64,
    /// GOP framebuffer description, or an empty one.
    pub framebuffer: Framebuffer,
    /// Initial APIC id of the boot CPU.
    pub boot_cpu_id: u64,
    /// TSC value read immediately before the jump.
    pub entry_counter: u64,
    /// TSC frequency in Hz, or 0 when unknown.
    pub counter_freq: u64,
    /// Physical address of the UEFI system table, or 0.
    pub uefi_system_table: u64,
    /// Set the `VERBOSE` flag when the loader log level is `debug`.
    pub verbose: bool,
}

/// Fill the contract structure. The caller must map every physical range before jumping.
pub fn assemble(parts: BootInfoParts) -> BootInfo {
    BootInfo {
        magic: BOOTINFO_MAGIC,
        version: BOOTINFO_VERSION,
        size: core::mem::size_of::<BootInfo>() as u32,
        arch: BOOT_ARCH,
        flags: flags::SERIAL_READY | if parts.verbose { flags::VERBOSE } else { 0 },
        hhdm_offset: HHDM_BASE,
        kernel_phys_base: parts.kernel_phys_base,
        kernel_virt_base: parts.kernel_virt_base,
        kernel_size: parts.kernel_size,
        memory_map_base: parts.memory_map_base,
        memory_map_len: parts.memory_map_len,
        memory_map_entry_size: core::mem::size_of::<raven_bootinfo::MemoryRegion>() as u64,
        initfs: parts.initfs,
        cmdline: parts.cmdline,
        dtb: parts.dtb,
        acpi_rsdp: parts.acpi_rsdp,
        uefi_system_table: parts.uefi_system_table,
        boot_cpu_id: parts.boot_cpu_id,
        entry_counter: parts.entry_counter,
        counter_freq: parts.counter_freq,
        framebuffer: parts.framebuffer,
    }
}

#[cfg(test)]
#[path = "bootinfo_ut.rs"]
mod tests;
