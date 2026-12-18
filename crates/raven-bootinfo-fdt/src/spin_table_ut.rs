// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

fn spin_table_tree(reserved: bool, slots: &[(u32, u64)]) -> Vec<u8> {
    let mut builder = Builder::new();
    if reserved {
        builder.reservation(0, 0x1000);
    }
    builder.begin("");
    builder.cells_prop("#address-cells", &[2]);
    builder.cells_prop("#size-cells", &[1]);
    builder.string_prop("compatible", "raspberrypi,4-model-b");
    builder.begin("memory@0");
    builder.string_prop("device_type", "memory");
    builder.cells_prop("reg", &[0, 0, 0x2000_0000]);
    builder.end();
    builder.begin("cpus");
    builder.cells_prop("#address-cells", &[1]);
    builder.cells_prop("#size-cells", &[0]);
    builder.string_prop("enable-method", "brcm,bcm2836-smp");
    for (cpu, address) in slots {
        builder.begin(&alloc::format!("cpu@{cpu}"));
        builder.string_prop("device_type", "cpu");
        builder.cells_prop("reg", &[*cpu]);
        builder.string_prop("enable-method", "spin-table");
        builder.prop("cpu-release-addr", &address.to_be_bytes());
        builder.end();
    }
    builder.end();
    builder.end();
    builder.finish()
}

#[test]
fn pi4_spin_table_page_is_mapped_but_unavailable_for_allocation() {
    let blob = spin_table_tree(true, &[(0, 0xd8), (3, 0xf0), (1, 0xe0), (2, 0xe8)]);
    let fdt = Fdt::parse(&blob).unwrap();
    assert_eq!(
        pi4_spin_table(&fdt),
        Ok([None, Some(0xe0), Some(0xe8), Some(0xf0)])
    );
    let (info, regions, _) = build(&blob, &params());
    for address in [0xe0, 0xe8, 0xf0] {
        assert_eq!(
            kind_at(&regions, &info, address),
            Some(MemoryKind::Reserved)
        );
    }
    assert_eq!(kind_at(&regions, &info, 0x1000), Some(MemoryKind::Usable));
}

#[test]
fn pi4_spin_table_rejects_unreserved_misaligned_or_reused_words() {
    for (reserved, slots, error) in [
        (false, &[(1, 0xe0)][..], Error::BadAddress),
        (true, &[(1, 0xe1)][..], Error::BadAddress),
        (true, &[(1, 0xe0), (2, 0xe0)][..], Error::BadProperty),
        (true, &[(1, 0xe0), (1, 0xe8)][..], Error::BadProperty),
    ] {
        let blob = spin_table_tree(reserved, slots);
        let fdt = Fdt::parse(&blob).unwrap();
        assert_eq!(pi4_spin_table(&fdt), Err(error));
    }
}
