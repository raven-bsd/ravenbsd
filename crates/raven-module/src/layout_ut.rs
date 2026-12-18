// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{Image, LayoutError, Permission};
use raven_elf::{ElfError, Machine};

const PAGE: usize = 4096;
const SECTION_TABLE: usize = 64;

fn section(image: &mut [u8], index: usize) -> &mut [u8] {
    let start = SECTION_TABLE + index * 64;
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
    image[40..48].copy_from_slice(&64u64.to_le_bytes());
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
