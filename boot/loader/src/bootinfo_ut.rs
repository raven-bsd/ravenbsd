// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the loader `BootInfo` assembly.

use super::*;
use raven_bootinfo::MemoryRegion;

fn parts() -> BootInfoParts {
    BootInfoParts {
        kernel_phys_base: 0x20_0000,
        kernel_virt_base: 0xFFFF_FFFF_8020_0000,
        kernel_size: 0x12_0000,
        memory_map_base: 0x30_0000,
        memory_map_len: 7,
        initfs: PhysRange {
            base: 0x40_0000,
            len: 0x2000,
        },
        cmdline: PhysRange {
            base: 0x50_0000,
            len: 23,
        },
        dtb: PhysRange { base: 0, len: 0 },
        acpi_rsdp: 0x60_0000,
        framebuffer: Framebuffer {
            base: 0xE000_0000,
            width: 1024,
            height: 768,
            stride_bytes: 4096,
            bits_per_pixel: 32,
            pixel_format: 1,
            reserved: 0,
        },
        boot_cpu_id: 3,
        entry_counter: 0x1234,
        counter_freq: 2_500_000_000,
        uefi_system_table: 0x70_0000,
        verbose: false,
    }
}

#[test]
fn fields_follow_the_contract() {
    let info = assemble(parts());
    assert_eq!(info.magic, BOOTINFO_MAGIC);
    assert_eq!(info.version, BOOTINFO_VERSION);
    assert_eq!(info.size as usize, core::mem::size_of::<BootInfo>());
    assert_eq!(info.arch, BOOT_ARCH);
    assert_eq!(info.hhdm_offset, HHDM_BASE);
    assert_eq!(info.kernel_phys_base, 0x20_0000);
    assert_eq!(info.kernel_virt_base, 0xFFFF_FFFF_8020_0000);
    assert_eq!(info.kernel_size, 0x12_0000);
    assert_eq!(info.memory_map_base, 0x30_0000);
    assert_eq!(info.memory_map_len, 7);
    assert_eq!(
        info.memory_map_entry_size,
        core::mem::size_of::<MemoryRegion>() as u64
    );
    assert_eq!(info.initfs.base, 0x40_0000);
    assert_eq!(info.initfs.len, 0x2000);
    assert_eq!(info.cmdline.base, 0x50_0000);
    assert_eq!(info.cmdline.len, 23);
    assert_eq!(info.dtb.len, 0);
    assert_eq!(info.acpi_rsdp, 0x60_0000);
    assert_eq!(info.uefi_system_table, 0x70_0000);
    assert_eq!(info.boot_cpu_id, 3);
    assert_eq!(info.entry_counter, 0x1234);
    assert_eq!(info.counter_freq, 2_500_000_000);
    assert_eq!(info.framebuffer.width, 1024);
}

/// S85i-X86-R03/R04: the scoped direct-boot path is the loader handoff, and it must carry the
/// ACPI RSDP, GOP framebuffer and memory map into `BootInfo` instead of bypassing them.
#[test]
fn direct_boot_preserves_acpi_framebuffer_and_memory_map() {
    let info = assemble(parts());
    assert_ne!(info.acpi_rsdp, 0, "ACPI RSDP is required for direct boot");
    assert_ne!(info.memory_map_base, 0, "memory map base is required");
    assert_ne!(info.memory_map_len, 0, "memory map length is required");
    assert_eq!(info.framebuffer.base, 0xE000_0000);
    assert_eq!(info.framebuffer.width, 1024);
    assert_eq!(info.framebuffer.height, 768);
    assert_eq!(info.framebuffer.stride_bytes, 4096);
    assert_eq!(info.framebuffer.bits_per_pixel, 32);
    assert_eq!(info.framebuffer.pixel_format, 1);
    assert_eq!(info.validate(), Ok(()));
}

#[test]
fn result_validates() {
    assert_eq!(assemble(parts()).validate(), Ok(()));
}

#[test]
fn serial_ready_is_always_set_and_verbose_is_optional() {
    let quiet = assemble(parts());
    assert_eq!(quiet.flags & flags::SERIAL_READY, flags::SERIAL_READY);
    assert_eq!(quiet.flags & flags::VERBOSE, 0);

    let mut verbose = parts();
    verbose.verbose = true;
    let loud = assemble(verbose);
    assert_eq!(loud.flags & flags::VERBOSE, flags::VERBOSE);
}

#[test]
fn empty_ranges_stay_empty() {
    let mut parts = parts();
    parts.initfs = PhysRange { base: 0, len: 0 };
    parts.cmdline = PhysRange { base: 0, len: 0 };
    let info = assemble(parts);
    assert_eq!(info.initfs, PhysRange { base: 0, len: 0 });
    assert_eq!(info.cmdline, PhysRange { base: 0, len: 0 });
}
