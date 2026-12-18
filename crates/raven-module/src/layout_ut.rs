// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

extern crate std;

use super::{
    EntryError, EntryPoints, Image, Layout, LayoutError, LinkError, Mapping, Mappings, Permission,
};
use raven_elf::{ElfError, Machine};
use std::vec;
use std::vec::Vec;

const PAGE: usize = 4096;
const SECTION_TABLE: usize = 64;

fn section(image: &mut [u8], index: usize) -> &mut [u8] {
    let table = u64::from_le_bytes(image[40..48].try_into().unwrap()) as usize;
    let start = table + index * 64;
    &mut image[start..start + 64]
}

fn put_section(
    image: &mut [u8],
    index: usize,
    kind: u32,
    flags: u64,
    align: u64,
    data: (u64, u64),
) {
    let (offset, size) = data;
    let header = section(image, index);
    header[4..8].copy_from_slice(&kind.to_le_bytes());
    header[8..16].copy_from_slice(&flags.to_le_bytes());
    header[24..32].copy_from_slice(&offset.to_le_bytes());
    header[32..40].copy_from_slice(&size.to_le_bytes());
    header[48..56].copy_from_slice(&align.to_le_bytes());
}

fn module(machine: u16) -> [u8; 536] {
    let mut image = [0; 536];
    image[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    image[16..18].copy_from_slice(&1u16.to_le_bytes()); // ET_REL
    image[18..20].copy_from_slice(&machine.to_le_bytes());
    image[20..24].copy_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
    image[40..48].copy_from_slice(&(SECTION_TABLE as u64).to_le_bytes());
    image[52..54].copy_from_slice(&64u16.to_le_bytes());
    image[58..60].copy_from_slice(&64u16.to_le_bytes());
    image[60..62].copy_from_slice(&7u16.to_le_bytes());
    // Text, read-only data, writable data, BSS, another text section, debug data.
    put_section(&mut image, 1, 1, 6, 4, (512, 4));
    put_section(&mut image, 2, 1, 2, 8192, (516, 4));
    put_section(&mut image, 3, 1, 3, 4, (520, 4));
    put_section(&mut image, 4, 8, 3, 16, (536, 32));
    put_section(&mut image, 5, 1, 6, 8, (524, 4));
    put_section(&mut image, 6, 1, 0, 1, (528, 8));
    image[512..536].copy_from_slice(b"textonlydataMOREexcluded");
    image
}

#[test]
fn groups_sections_by_final_permission_and_zeroes_alignment_gaps_and_bss() {
    for (number, machine) in [(183, Machine::Aarch64), (62, Machine::X86_64)] {
        let object = module(number);
        let image = Image::parse(&object, machine, PAGE).expect("relocatable object");
        let text = image.region(Permission::ReadExecute);
        let rodata = image.region(Permission::ReadOnly);
        let data = image.region(Permission::ReadWrite);
        assert_eq!((text.size, text.align), (PAGE, PAGE));
        assert_eq!((rodata.size, rodata.align), (PAGE, 2 * PAGE));
        assert_eq!((data.size, data.align), (PAGE, PAGE));
        assert_eq!(image.placement(5), Some((Permission::ReadExecute, 8)));
        assert_eq!(image.placement(4), Some((Permission::ReadWrite, 16)));
        assert_eq!(image.placement(6), None);

        let mut destination = [0xff; PAGE];
        image
            .populate(Permission::ReadExecute, &mut destination)
            .unwrap();
        assert_eq!(&destination[..12], b"text\0\0\0\0MORE");
        assert!(destination[12..].iter().all(|&byte| byte == 0));
        image
            .populate(Permission::ReadOnly, &mut destination)
            .unwrap();
        assert_eq!(&destination[..4], b"only");
        assert!(destination[4..].iter().all(|&byte| byte == 0));
        image
            .populate(Permission::ReadWrite, &mut destination)
            .unwrap();
        assert_eq!(&destination[..4], b"data");
        assert!(destination[4..].iter().all(|&byte| byte == 0));
    }
}

#[test]
fn rejects_object_bodies_that_cannot_be_loaded() {
    let mut object = module(183);
    let machine = Machine::Aarch64;
    assert_eq!(
        Image::parse(&object, Machine::X86_64, PAGE).err(),
        Some(LayoutError::Elf(ElfError::BadMachine))
    );
    assert_eq!(
        Image::parse(&object, machine, 1000).err(),
        Some(LayoutError::InvalidPageSize)
    );

    put_section(&mut object, 1, 1, 7, 4, (512, 4)); // SHF_WRITE | SHF_EXECINSTR
    assert_eq!(
        Image::parse(&object, machine, PAGE).err(),
        Some(LayoutError::WritableAndExecutable(1))
    );
    put_section(&mut object, 1, 1, 6, 3, (512, 4));
    assert_eq!(
        Image::parse(&object, machine, PAGE).err(),
        Some(LayoutError::InvalidSection(1))
    );
    put_section(&mut object, 1, 1, 6, 4, (536, 4));
    assert_eq!(
        Image::parse(&object, machine, PAGE).err(),
        Some(LayoutError::InvalidSection(1))
    );
    put_section(&mut object, 1, 1, 6, 4, (512, 4));
    put_section(&mut object, 4, 8, 3, 16, (536, u64::MAX));
    assert_eq!(
        Image::parse(&object, machine, PAGE).err(),
        Some(LayoutError::SizeOverflow)
    );
    put_section(&mut object, 4, 8, 0x403, 16, (536, 32)); // SHF_TLS
    assert_eq!(
        Image::parse(&object, machine, PAGE).err(),
        Some(LayoutError::InvalidSection(4))
    );
    put_section(&mut object, 4, 8, 3, 16, (536, 32));
    put_section(&mut object, 1, 1, 2, 4, (512, 4));
    put_section(&mut object, 5, 1, 2, 8, (524, 4));
    assert_eq!(
        Image::parse(&object, machine, PAGE).err(),
        Some(LayoutError::MissingText)
    );
}

#[test]
fn populate_rejects_the_wrong_region_size_before_modifying_the_destination() {
    let object = module(183);
    let image = Image::parse(&object, Machine::Aarch64, PAGE).unwrap();
    let mut destination = [0xab; PAGE - 1];
    assert_eq!(
        image.populate(Permission::ReadExecute, &mut destination),
        Err(LayoutError::RegionSize)
    );
    assert!(destination.iter().all(|&byte| byte == 0xab));
}

#[test]
fn early_layout_reserves_exact_aligned_ranges_without_a_heap() {
    let mut object = module(183);
    // Keep an alignment hole before the text; the permission regions must not share pages.
    put_section(&mut object, 1, 1, 6, 16384, (512, 4));
    let early = Layout::measure(&object, Machine::Aarch64, PAGE).unwrap();
    assert_eq!(early.alignment(), 16384);
    assert_eq!(early.size(), 20480);
    assert_eq!(early.region(Permission::ReadOnly).offset, 0);
    assert_eq!(early.region(Permission::ReadWrite).offset, 4096);
    assert_eq!(early.region(Permission::ReadExecute).offset, 16384);
    assert_eq!(
        Image::parse(&object, Machine::Aarch64, PAGE)
            .unwrap()
            .layout(),
        early
    );

    put_section(&mut object, 1, 1, 7, 16384, (512, 4));
    assert_eq!(
        Layout::measure(&object, Machine::Aarch64, PAGE).err(),
        Some(LayoutError::WritableAndExecutable(1))
    );
}

fn relocation(target: &mut [u8], offset: u64, symbol: u32, kind: u32, addend: i64) {
    target[..8].copy_from_slice(&offset.to_le_bytes());
    target[8..12].copy_from_slice(&kind.to_le_bytes());
    target[12..16].copy_from_slice(&symbol.to_le_bytes());
    target[16..24].copy_from_slice(&addend.to_le_bytes());
}

fn object_with_symbols(machine: u16) -> Vec<u8> {
    let mut object = vec![0; 1792];
    object[..536].copy_from_slice(&module(machine));
    object.copy_within(64..512, 640);
    object[40..48].copy_from_slice(&640u64.to_le_bytes());
    object[60..62].copy_from_slice(&11u16.to_le_bytes());
    put_section(&mut object, 7, 2, 0, 8, (1344, 72)); // .symtab
    section(&mut object, 7)[40..44].copy_from_slice(&8u32.to_le_bytes());
    section(&mut object, 7)[56..64].copy_from_slice(&24u64.to_le_bytes());
    put_section(&mut object, 8, 3, 0, 1, (1416, 14)); // .strtab
    object[1416..1430].copy_from_slice(b"\0remote\0local\0");
    // Undefined external function and a definition in the second text section.
    object[1368..1372].copy_from_slice(&1u32.to_le_bytes());
    object[1372] = 0x12; // STB_GLOBAL, STT_FUNC
    object[1392..1396].copy_from_slice(&8u32.to_le_bytes());
    object[1396] = 0x12;
    object[1398..1400].copy_from_slice(&5u16.to_le_bytes());
    object[1408..1416].copy_from_slice(&4u64.to_le_bytes());
    for (index, target, offset) in [(9, 1u32, 1440u64), (10, 3, 1464)] {
        put_section(&mut object, index, 4, 0, 8, (offset, 24)); // SHT_RELA
        let header = section(&mut object, index);
        header[40..44].copy_from_slice(&7u32.to_le_bytes());
        header[44..48].copy_from_slice(&target.to_le_bytes());
        header[56..64].copy_from_slice(&24u64.to_le_bytes());
    }
    put_section(&mut object, 3, 1, 3, 4, (520, 8));
    object
}

fn mappings<'a>(rodata: &'a mut [u8], data: &'a mut [u8], text: &'a mut [u8]) -> Mappings<'a> {
    Mappings {
        rodata: Mapping {
            address: 0x20_000,
            bytes: rodata,
        },
        data: Mapping {
            address: 0x30_000,
            bytes: data,
        },
        text: Mapping {
            address: 0x10_000,
            bytes: text,
        },
    }
}

#[test]
fn links_external_calls_and_local_pointers_for_each_architecture() {
    for (number, machine, call, absolute, addend, instruction, expected) in [
        (62, Machine::X86_64, 4, 1, -4, 0, 0xfc),
        (183, Machine::Aarch64, 283, 257, 0, 0x9400_0000, 0x9400_0040),
    ] {
        let mut object = object_with_symbols(number);
        object[512..516].copy_from_slice(&u32::to_le_bytes(instruction));
        relocation(&mut object[1440..1464], 0, 1, call, addend);
        relocation(&mut object[1464..1488], 0, 2, absolute, 0);
        let image = Image::parse(&object, machine, PAGE).unwrap();
        let (mut rodata, mut data, mut text) = ([0; PAGE], [0; PAGE], [0; PAGE]);
        image
            .link(mappings(&mut rodata, &mut data, &mut text), |name| {
                (name == "remote").then_some(0x10_100)
            })
            .unwrap();
        assert_eq!(&text[..4], &u32::to_le_bytes(expected));
        assert_eq!(&text[8..12], b"MORE");
        assert_eq!(&data[..8], &0x10_008u64.to_le_bytes());
        assert_eq!(&rodata[..4], b"only");
    }
}

#[test]
fn linking_errors_leave_every_mapping_untouched() {
    let mut object = object_with_symbols(62);
    relocation(&mut object[1440..1464], 0, 1, 4, -4);
    let (mut rodata, mut data, mut text) = ([0xda; PAGE], [0xdb; PAGE], [0xdc; PAGE]);
    for (kind, offset, target, error) in [
        (1, 0, None, LinkError::UndefinedSymbol),
        (1, 2, Some(0x10_100), LinkError::TargetRange),
        (1, 0, Some(0x8_0000_0000), LinkError::Displacement),
        (67, 0, Some(0x10_100), LinkError::UnsupportedRelocation(67)),
    ] {
        relocation(&mut object[1464..1488], offset, 1, kind, 0);
        if error == LinkError::UndefinedSymbol || error == LinkError::Displacement {
            relocation(&mut object[1464..1488], 0, 1, 2, 0);
        }
        let image = Image::parse(&object, Machine::X86_64, PAGE).unwrap();
        let mut requested = 0;
        let result = image.link(mappings(&mut rodata, &mut data, &mut text), |_| {
            requested += 1;
            if requested == 1 {
                Some(0x10_100)
            } else {
                target
            }
        });
        assert_eq!(result, Err(error));
        assert!(rodata.iter().all(|&byte| byte == 0xda));
        assert!(data.iter().all(|&byte| byte == 0xdb));
        assert!(text.iter().all(|&byte| byte == 0xdc));
    }
}

#[test]
fn linking_rejects_misaligned_or_overlapping_final_addresses() {
    let object = module(183);
    let image = Image::parse(&object, Machine::Aarch64, PAGE).unwrap();
    let (mut rodata, mut data, mut text) = ([0xda; PAGE], [0xdb; PAGE], [0xdc; PAGE]);
    let mut regions = mappings(&mut rodata, &mut data, &mut text);
    regions.rodata.address += PAGE as u64; // Aligned to a page, but not to this ELF region.
    assert_eq!(
        image.link(regions, |_| None),
        Err(LinkError::InvalidMapping)
    );
    let mut regions = mappings(&mut rodata, &mut data, &mut text);
    regions.data.address = regions.text.address;
    assert_eq!(
        image.link(regions, |_| None),
        Err(LinkError::InvalidMapping)
    );
    assert!(text.iter().all(|&byte| byte == 0xdc));
}

#[test]
fn links_aarch64_page_relative_load_and_address_materialization() {
    let mut object = object_with_symbols(183);
    put_section(&mut object, 1, 1, 6, 4, (1600, 12));
    for (offset, template) in [
        (1600, 0x9000_0008u32),
        (1604, 0xf940_0108),
        (1608, 0x9100_0108),
    ] {
        object[offset..offset + 4].copy_from_slice(&template.to_le_bytes());
    }
    put_section(&mut object, 9, 4, 0, 8, (1680, 72));
    let header = section(&mut object, 9);
    header[40..44].copy_from_slice(&7u32.to_le_bytes());
    header[44..48].copy_from_slice(&1u32.to_le_bytes());
    header[56..64].copy_from_slice(&24u64.to_le_bytes());
    relocation(&mut object[1680..1704], 0, 1, 275, 0); // ADR_PREL_PG_HI21
    relocation(&mut object[1704..1728], 4, 1, 286, 0); // LDST64_ABS_LO12_NC
    relocation(&mut object[1728..1752], 8, 1, 277, 0); // ADD_ABS_LO12_NC
    relocation(&mut object[1464..1488], 0, 2, 257, 0);

    let image = Image::parse(&object, Machine::Aarch64, PAGE).unwrap();
    let (mut rodata, mut data, mut text) = ([0; PAGE], [0; PAGE], [0; PAGE]);
    image
        .link(mappings(&mut rodata, &mut data, &mut text), |_| {
            Some(0x32_128)
        })
        .unwrap();
    // The ADRP and LDR words are also produced by lld --no-relax with these addresses.
    for (offset, expected) in [(0, 0xd000_0108u32), (4, 0xf940_9508), (8, 0x9104_a108)] {
        assert_eq!(&text[offset..offset + 4], &expected.to_le_bytes());
    }

    assert_eq!(
        image.link(mappings(&mut rodata, &mut data, &mut text), |_| Some(
            0x32_129
        )),
        Err(LinkError::Displacement)
    );
    assert_eq!(
        image.link(mappings(&mut rodata, &mut data, &mut text), |_| Some(
            0x1_0001_0000
        )),
        Err(LinkError::Displacement)
    );
}

#[test]
fn links_aarch64_tail_branches_and_unsigned_offset_loads() {
    let mut object = object_with_symbols(183);
    relocation(&mut object[1464..1488], 0, 2, 257, 0);
    let (mut rodata, mut data, mut text) = ([0; PAGE], [0; PAGE], [0; PAGE]);

    for (kind, template, target, expected) in [
        (282, 0x1400_0000u32, 0x0ff00, 0x17ff_ffc0u32), // B, not BL
        (278, 0x3940_0000, 0x32130, 0x3944_c000),       // LDRB
        (284, 0x7940_0000, 0x32130, 0x7942_6000),       // LDRH
        (285, 0xb940_0000, 0x32130, 0xb941_3000),       // LDR W
        (286, 0xf940_0000, 0x32130, 0xf940_9800),       // LDR X
        (299, 0x3dc0_0000, 0x32130, 0x3dc0_4c00),       // LDR Q
    ] {
        object[512..516].copy_from_slice(&template.to_le_bytes());
        relocation(&mut object[1440..1464], 0, 1, kind, 0);
        let image = Image::parse(&object, Machine::Aarch64, PAGE).unwrap();
        image
            .link(mappings(&mut rodata, &mut data, &mut text), |_| {
                Some(target)
            })
            .unwrap_or_else(|error| panic!("relocation {kind}: {error:?}"));
        assert_eq!(&text[..4], &expected.to_le_bytes());
    }

    // LDST128 cannot patch a byte load; its immediate scales differently.
    object[512..516].copy_from_slice(&0x3940_0000u32.to_le_bytes());
    let image = Image::parse(&object, Machine::Aarch64, PAGE).unwrap();
    assert_eq!(
        image.link(mappings(&mut rodata, &mut data, &mut text), |_| Some(
            0x32130
        )),
        Err(LinkError::InvalidInstruction)
    );
}

#[test]
fn links_x86_absolute_32_bit_values_with_the_required_extension() {
    let mut object = object_with_symbols(62);
    relocation(&mut object[1440..1464], 0, 2, 4, -4);
    let (mut rodata, mut data, mut text) = ([0; PAGE], [0; PAGE], [0; PAGE]);
    let high_kernel_address = 0xffff_ffff_8123_4567;
    for (kind, target, expected) in [
        (10, 0xff23_4567, Ok(0xff23_4567u32)),
        (10, high_kernel_address, Err(LinkError::Displacement)),
        (11, high_kernel_address, Ok(0x8123_4567)),
        (11, 0x8123_4567, Err(LinkError::Displacement)),
    ] {
        relocation(&mut object[1464..1488], 0, 1, kind, 0);
        let image = Image::parse(&object, Machine::X86_64, PAGE).unwrap();
        let actual = image
            .link(mappings(&mut rodata, &mut data, &mut text), |_| {
                Some(target)
            })
            .map(|()| u32::from_le_bytes(data[..4].try_into().unwrap()));
        assert_eq!(actual, expected);
    }
}

fn object_with_entry_points() -> Vec<u8> {
    let mut object = object_with_symbols(183);
    let strings = b"\0raven_module_init\0raven_module_fini\0";
    put_section(&mut object, 8, 3, 0, 1, (1512, strings.len() as u64));
    object[1512..1512 + strings.len()].copy_from_slice(strings);
    // Both definitions are global functions, in the first and second text sections.
    object[1374..1376].copy_from_slice(&1u16.to_le_bytes());
    object[1384..1392].copy_from_slice(&4u64.to_le_bytes());
    object[1392..1396].copy_from_slice(&19u32.to_le_bytes());
    object
}

#[test]
fn entry_points_translate_two_global_function_definitions_to_text_offsets() {
    let object = object_with_entry_points();
    let image = Image::parse(&object, Machine::Aarch64, PAGE).unwrap();
    assert_eq!(image.entry_points(), Ok(EntryPoints { init: 0, fini: 8 }));
}

#[test]
fn entry_points_reject_undefined_duplicate_non_text_and_outside_functions() {
    let mut object = object_with_entry_points();
    let entries = |object: &[u8]| {
        Image::parse(object, Machine::Aarch64, PAGE)
            .unwrap()
            .entry_points()
    };
    object[1374..1376].copy_from_slice(&0u16.to_le_bytes());
    assert_eq!(entries(&object), Err(EntryError::InvalidEntry));
    object[1374..1376].copy_from_slice(&3u16.to_le_bytes());
    assert_eq!(entries(&object), Err(EntryError::InvalidEntry));
    object[1374..1376].copy_from_slice(&1u16.to_le_bytes());
    object[1376..1384].copy_from_slice(&4u64.to_le_bytes());
    assert_eq!(entries(&object), Err(EntryError::InvalidEntry));
    object[1376..1384].copy_from_slice(&0u64.to_le_bytes());
    object[1372] = 0x11; // STB_GLOBAL, STT_OBJECT
    assert_eq!(entries(&object), Err(EntryError::InvalidEntry));
    object[1372] = 0x12;
    object[1392..1396].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(entries(&object), Err(EntryError::DuplicateEntry));
    object[1392..1396].copy_from_slice(&0u32.to_le_bytes());
    assert_eq!(entries(&object), Err(EntryError::MissingEntry));
}
