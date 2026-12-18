// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::dma_fdt::device_dma_ranges;
use super::dma_range::DmaRange;
use raven_fdt_lite::Fdt;

#[test]
fn shipped_pci_bar_uses_the_same_domain_as_its_host_controller() {
    let bytes = std::env::var("RAVEN_TEST_PI4_DTB")
        .map(|path| std::fs::read(path).unwrap())
        .unwrap_or_else(|_| tree(false, false, false));
    let fdt = Fdt::parse(&bytes).unwrap();
    let controller = device_dma_ranges(&fdt, 0xfd500000, 0xa000)
        .unwrap()
        .expect("PCI host controller");
    let bar = device_dma_ranges(&fdt, 0x600000000, 4096)
        .unwrap()
        .expect("PCI BAR aperture");
    assert_eq!(bar, controller);
}

#[test]
fn pci_bar_mapping_keeps_the_bridge_dma_domain() {
    use super::dma_range::{DmaHints, DmaSelection};
    let bytes = tree(false, false, false);
    let fdt = Fdt::parse(&bytes).unwrap();
    let fallback = DmaRange::new(0, 0xc0000000, 0x40000000).unwrap();
    let mut hints = DmaHints::new();
    // pcid first maps the host controller, then opens the translated xHCI BAR
    // for devd, then allocates the config snapshot and device DMA.
    for (phys, len) in [(0xfd500000, 0xa000), (0x600000000, 4096)] {
        hints.set(
            22,
            DmaSelection::from_ranges(device_dma_ranges(&fdt, phys, len)),
        );
        let ranges = hints.get(22).ranges(fallback).unwrap();
        assert_eq!(
            ranges[0].translate(0x08cf1000, 262144),
            Some(0x108cf1000),
            "MMIO {phys:#x}: xHCI DMA must use the PCI bridge, not the SoC alias",
        );
    }
}

#[test]
fn pci_apertures_use_parent_translation_and_whole_memory_windows() {
    let bytes = pci_tree(&[
        0x02000000, 0, 0xf8000000, 5, 0, 0, 0x04000000, 0x43000000, 2, 0, 5, 0x04000000, 0,
        0x02000000, 0x01000000, 0, 0, 5, 0x06000000, 0, 0x10000,
    ]);
    let fdt = Fdt::parse(&bytes).unwrap();
    for (phys, length) in [
        (0x600000000, 4096),
        (0x603fff000, 4096),
        (0x604000000, 4096),
        (0x605fff000, 4096),
    ] {
        let ranges = device_dma_ranges(&fdt, phys, length).unwrap().unwrap();
        assert_eq!(ranges[0].translate(0x08cf1000, 262144), Some(0x108cf1000));
    }
    for (phys, length) in [
        (0x5fffff000, 4096), // before the aperture
        (0x603fff000, 8192), // straddles two apertures
        (0x606000000, 4096), // IO window, not MMIO
        (0x500000000, 4096), // untranslated parent address
        (0xf8000000, 4096),  // PCI bus address, not CPU physical address
    ] {
        assert_eq!(device_dma_ranges(&fdt, phys, length), Ok(None));
    }
}

#[test]
fn malformed_pci_apertures_fail_closed() {
    for ranges in [
        vec![0x02000000, 0, 0xf8000000, 5, 0, 0], // truncated entry
        vec![0x02000000, 0, 0, u32::MAX, 0xfffff000, 0, 0x2000], // parent overflow
        vec![0x03000000, u32::MAX, 0xfffff000, 5, 0, 0, 0x2000], // child overflow
        vec![0x02000000, 0, 0, 5, 0x07fff000, 0, 0x2000], // crosses parent range
    ] {
        let bytes = pci_tree(&ranges);
        let fdt = Fdt::parse(&bytes).unwrap();
        assert_eq!(device_dma_ranges(&fdt, 0x600000000, 4096), Err(()));
    }
    for ranges in [&[][..], &[0x02000000, 0, 0, 5, 0, 0, 0][..]] {
        let bytes = pci_tree(ranges);
        let fdt = Fdt::parse(&bytes).unwrap();
        assert_eq!(device_dma_ranges(&fdt, 0x600000000, 4096), Ok(None));
    }
}

fn pci_tree(ranges: &[u32]) -> Vec<u8> {
    let mut b = Builder::default();
    b.begin("");
    b.cells("#address-cells", &[2]);
    b.cells("#size-cells", &[2]);
    b.begin("bus");
    b.cells("#address-cells", &[2]);
    b.cells("#size-cells", &[2]);
    b.cells("ranges", &[5, 0, 6, 0, 0, 0x08000000]);
    b.begin("pci");
    b.prop("device_type", b"pci\0");
    b.cells("#address-cells", &[3]);
    b.cells("#size-cells", &[2]);
    b.cells("ranges", ranges);
    b.cells("dma-ranges", &[0x02000000, 1, 0, 0, 0, 0, 0xc0000000]);
    b.end();
    b.end();
    b.end();
    b.finish()
}

#[test]
fn shipped_genet_uses_scb_ram_not_soc_alias() {
    let bytes = std::env::var("RAVEN_TEST_PI4_DTB")
        .map(|path| std::fs::read(path).unwrap())
        .unwrap_or_else(|_| tree(false, false, false));
    let fdt = Fdt::parse(&bytes).unwrap();
    let ranges = device_dma_ranges(&fdt, 0xfd58_0000, 0x10000)
        .unwrap()
        .unwrap();
    assert_eq!(ranges.len(), 2);
    assert_eq!(ranges[0].bus_base, 0x4_7c00_0000);
    assert_eq!(
        ranges[1].translate(0x0100_0000, 0x100000),
        Some(0x0100_0000)
    );
    assert_eq!(ranges[0].allocation_bounds(32, 4096), None);
    assert_eq!(ranges[1].diagnostic_offset(), 0);
    assert_eq!(ranges[1].diagnostic_end(), 0x4_0000_0000);
}

#[test]
fn allocation_enforces_lower_upper_mask_and_translation() {
    let range = DmaRange::new(0x8000, 0x2000, 0x8000).unwrap();
    assert_eq!(range.allocation_bounds(32, 4096), Some((8, 16)));
    assert_eq!(range.translate(0x8000, 0x8000), Some(0x2000));
    assert_eq!(range.translate(0x7000, 4096), None);
    assert_eq!(range.translate(0xf000, 4097), None);
    let alias = DmaRange::new(0, 0xc000_0000, 0x8000_0000).unwrap();
    assert_eq!(alias.allocation_bounds(32, 4096), Some((0, 0x40000)));
    assert_eq!(alias.allocation_bounds(31, 4096), None);
    assert_eq!(
        DmaRange::IDENTITY.allocation_bounds(64, 4096),
        Some((0, 1 << 52))
    );
    assert!(DmaRange::new(u64::MAX, 0, 2).is_none());
    assert!(DmaRange::new(0, u64::MAX, 2).is_none());
    assert!(DmaRange::new(0, 0, 0).is_none());
    assert_eq!(
        DmaRange::new(1, 0, 8192)
            .unwrap()
            .allocation_bounds(32, 4096),
        None
    );
}

#[test]
fn realistic_ranges_survive_order_and_device_changes() {
    use super::dma_range::{DmaHints, DmaSelection};
    let bytes = tree(true, false, false);
    let fdt = Fdt::parse(&bytes).unwrap();
    let genet = device_dma_ranges(&fdt, 0xfd58_0000, 0x10000)
        .unwrap()
        .unwrap();
    assert_eq!(genet[0].translate(0x1000000, 4096), Some(0x1000000));
    let emmc = device_dma_ranges(&fdt, 0xfe34_0000, 0x1000)
        .unwrap()
        .unwrap();
    assert_eq!(emmc[0].translate(0x1000000, 4096), Some(0xc1000000));
    let pci = device_dma_ranges(&fdt, 0xfd50_0000, 0xa000)
        .unwrap()
        .unwrap();
    assert_eq!(pci[0].translate(0x1000000, 4096), Some(0x101000000));
    assert_eq!(device_dma_ranges(&fdt, 0x9000000, 4096), Ok(None));
    let mut hints = DmaHints::new();
    let fallback = DmaRange::new(0, 0xc0000000, 0x40000000).unwrap();
    for ranges in [pci, genet, emmc] {
        hints.set(42, DmaSelection::from_ranges(Ok(Some(ranges.clone()))));
        assert_eq!(hints.get(42).ranges(fallback), Some(ranges));
    }
    let retained = hints.get(42).ranges(fallback).unwrap()[0];
    hints.set(42, DmaSelection::Identity);
    assert_eq!(
        hints.get(42).ranges(fallback),
        Some(vec![DmaRange::IDENTITY])
    );
    assert_eq!(retained.translate(0x1000000, 4096), Some(0xc1000000));
    hints.set(42, DmaSelection::Invalid);
    assert_eq!(hints.get(42).ranges(fallback), None);
    hints.set(42, DmaSelection::Fallback);
    assert_eq!(hints.get(42).ranges(fallback), Some(vec![fallback]));
    assert_eq!(hints.get(99), DmaSelection::Fallback);
}

#[test]
fn malformed_is_not_identity_and_subpage_matching_is_bounded() {
    for (malformed, empty) in [(true, false), (false, true)] {
        let bytes = tree(false, malformed, empty);
        let fdt = Fdt::parse(&bytes).unwrap();
        let result = device_dma_ranges(&fdt, 0xfd580000, 0x10000);
        if malformed {
            assert_eq!(result, Err(()));
        } else {
            assert_eq!(result, Ok(Some(vec![])));
        }
        assert_eq!(device_dma_ranges(&fdt, 0xfd580000, 0x11000), Ok(None));
        assert!(device_dma_ranges(&fdt, u64::MAX, 4096).is_err());
    }
}

// Exact shipped Pi bus shapes, with controllable ordering and invalid data.
fn tree(reverse: bool, malformed: bool, empty: bool) -> Vec<u8> {
    let mut b = Builder::default();
    b.begin("");
    b.cells("#address-cells", &[2]);
    b.cells("#size-cells", &[1]);
    b.begin("scb");
    b.cells("#address-cells", &[2]);
    b.cells("#size-cells", &[2]);
    b.cells("ranges", &[0, 0x7c000000, 0, 0xfc000000, 0, 0x03800000]);
    let peripheral = [4, 0x7c000000, 0, 0xfc000000, 0, 0x03800000];
    let ram = [0, 0, 0, 0, 4, 0];
    let mut dma = if reverse {
        [ram, peripheral].concat()
    } else {
        [peripheral, ram].concat()
    };
    if malformed {
        dma.pop();
    }
    if empty {
        dma.clear();
    }
    b.cells("dma-ranges", &dma);
    b.begin("ethernet@7d580000");
    b.cells("reg", &[0, 0x7d580000, 0, 0x10000]);
    b.end();
    b.end();
    b.begin("emmc2bus");
    b.cells("#address-cells", &[2]);
    b.cells("#size-cells", &[1]);
    b.cells("ranges", &[0, 0x7e000000, 0, 0xfe000000, 0x1800000]);
    b.cells("dma-ranges", &[0, 0xc0000000, 0, 0, 0x40000000]);
    b.begin("mmc@7e340000");
    b.cells("reg", &[0, 0x7e340000, 0x100]);
    b.end();
    b.end();
    b.begin("pcie@7d500000");
    b.prop("compatible", b"brcm,bcm2711-pcie\0");
    b.prop("device_type", b"pci\0");
    b.cells("#address-cells", &[3]);
    b.cells("#size-cells", &[2]);
    b.cells("reg", &[0, 0xfd500000, 0x9310]);
    b.cells("ranges", &[0x02000000, 0, 0xf8000000, 6, 0, 0, 0x04000000]);
    b.cells("dma-ranges", &[0x02000000, 1, 0, 0, 0, 0, 0xc0000000]);
    b.end();
    b.end();
    b.finish()
}

#[derive(Default)]
struct Builder {
    structure: Vec<u8>,
    strings: Vec<u8>,
}
impl Builder {
    fn word(&mut self, n: u32) {
        self.structure.extend_from_slice(&n.to_be_bytes());
    }
    fn align(&mut self) {
        while !self.structure.len().is_multiple_of(4) {
            self.structure.push(0);
        }
    }
    fn begin(&mut self, name: &str) {
        self.word(1);
        self.structure.extend_from_slice(name.as_bytes());
        self.structure.push(0);
        self.align();
    }
    fn end(&mut self) {
        self.word(2);
    }
    fn prop(&mut self, name: &str, bytes: &[u8]) {
        let at = self.strings.len() as u32;
        self.strings.extend_from_slice(name.as_bytes());
        self.strings.push(0);
        self.word(3);
        self.word(bytes.len() as u32);
        self.word(at);
        self.structure.extend_from_slice(bytes);
        self.align();
    }
    fn cells(&mut self, name: &str, values: &[u32]) {
        self.prop(
            name,
            &values
                .iter()
                .flat_map(|v| v.to_be_bytes())
                .collect::<Vec<_>>(),
        );
    }
    fn finish(mut self) -> Vec<u8> {
        self.word(9);
        let strings = 56 + self.structure.len() as u32;
        let total = strings + self.strings.len() as u32;
        let mut bytes: Vec<u8> = [
            0xd00dfeed,
            total,
            56,
            strings,
            40,
            17,
            16,
            0,
            self.strings.len() as u32,
            self.structure.len() as u32,
        ]
        .into_iter()
        .flat_map(u32::to_be_bytes)
        .collect();
        bytes.extend_from_slice(&[0; 16]);
        bytes.extend(self.structure);
        bytes.extend(self.strings);
        bytes
    }
}
