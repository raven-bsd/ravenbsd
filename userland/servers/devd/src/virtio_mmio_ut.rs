// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the virtio-mmio identity probe and device selection.

use alloc::string::ToString;
use alloc::vec;

use raven_fdt_lite::DmaWindow;
use raven_proto_dev::DriverSpec;

use super::*;
use crate::dtb::{GicInterrupt, RegWindow};

/// A register file laid out like the first page of a virtio-mmio transport.
fn registers(magic: u32, version: u32, device: u32) -> Vec<u32> {
    let mut words = vec![0u32; IDENTITY_PAGE / 4];
    words[MAGIC_VALUE / 4] = magic;
    words[VERSION_REG / 4] = version;
    words[DEVICE_ID / 4] = device;
    words[DEVICE_FEATURES / 4] = 0x0100_0000;
    words[STATUS / 4] = 0;
    words
}

fn identity(words: &[u32]) -> Option<Identity> {
    Identity::read(|offset| words.get(offset / 4).copied())
}

fn device(path: &str, base: u64) -> DeviceSpec {
    DeviceSpec {
        genet_phy: None,
        path: path.to_string(),
        compatibles: vec![COMPATIBLE.to_string()],
        regs: vec![RegWindow { base, size: 0x200 }],
        dma: Vec::<DmaWindow>::new(),
        interrupts: Vec::<GicInterrupt>::new(),
    }
}

fn driver(device_id: Option<u32>) -> DriverSpec {
    let mut args = vec!["transport=mmio".to_string(), "bar=0".to_string()];
    if let Some(id) = device_id {
        args.push(alloc::format!("device_id={id}"));
    }
    DriverSpec {
        name: "virtio-net".to_string(),
        vendor: 0,
        device: 0,
        compatible: Some(COMPATIBLE.to_string()),
        exec: "/usr/libexec/virtio-net".to_string(),
        args,
        cycles: 1,
    }
}

#[test]
fn identity_reads_magic_version_device_status_and_features() {
    let words = registers(MAGIC, VERSION, 1);
    let found = identity(&words).expect("identity");
    assert_eq!(found.magic, 0x7472_6976);
    assert_eq!(found.version, 2);
    assert_eq!(found.device_id, 1);
    assert_eq!(found.status, 0);
    assert_eq!(found.features, 0x0100_0000);
}

#[test]
fn empty_slot_is_not_a_match() {
    let empty = identity(&registers(MAGIC, VERSION, 0)).expect("identity");
    assert!(!empty.matches(1));
}

#[test]
fn foreign_device_is_not_a_match() {
    let block = identity(&registers(MAGIC, VERSION, 2)).expect("identity");
    assert!(!block.matches(1));
}

#[test]
fn legacy_transport_is_not_a_match() {
    let legacy = identity(&registers(MAGIC, 1, 1)).expect("identity");
    assert!(!legacy.matches(1));
}

#[test]
fn selects_device_one_after_an_empty_first_slot() {
    let devices = vec![
        device("/virtio_mmio@a000000", 0x0a00_0000),
        device("/virtio_mmio@a000200", 0x0a00_0200),
    ];
    let found = select(&devices, 1, |candidate| {
        if candidate.path.ends_with("a000000") {
            identity(&registers(MAGIC, VERSION, 0))
        } else {
            identity(&registers(MAGIC, VERSION, 1))
        }
    })
    .expect("the net device");
    assert_eq!(found.path, "/virtio_mmio@a000200");
}

#[test]
fn skips_empty_and_foreign_slots_before_the_requested_device() {
    let devices = vec![
        device("/virtio_mmio@a000000", 0x0a00_0000),
        device("/virtio_mmio@a000200", 0x0a00_0200),
        device("/virtio_mmio@a000400", 0x0a00_0400),
        device("/virtio_mmio@a000600", 0x0a00_0600),
    ];
    let found = select(&devices, 2, |candidate| match candidate.path.as_str() {
        "/virtio_mmio@a000000" => identity(&registers(MAGIC, VERSION, 0)),
        "/virtio_mmio@a000200" => identity(&registers(MAGIC, VERSION, 4)),
        "/virtio_mmio@a000400" => identity(&registers(MAGIC, VERSION, 2)),
        _ => None,
    })
    .expect("the block device");
    assert_eq!(found.path, "/virtio_mmio@a000400");
}

#[test]
fn no_match_scans_every_node_and_selects_nothing() {
    let devices = vec![
        device("/virtio_mmio@a000000", 0x0a00_0000),
        device("/virtio_mmio@a000200", 0x0a00_0200),
    ];
    let mut probed = 0usize;
    let found = select(&devices, 1, |_| {
        probed += 1;
        Some(identity(&registers(MAGIC, VERSION, 0)).expect("identity"))
    });
    assert!(found.is_none());
    assert_eq!(probed, devices.len());
}

#[test]
fn driver_device_id_selects_the_matching_node_not_the_first() {
    let devices = vec![
        device("/virtio_mmio@a000000", 0x0a00_0000),
        device("/virtio_mmio@a000200", 0x0a00_0200),
    ];
    let drivers = vec![driver(Some(1))];
    let matched = match_drivers(&devices, &drivers, |candidate| {
        if candidate.path.ends_with("a000000") {
            identity(&registers(MAGIC, VERSION, 0))
        } else {
            identity(&registers(MAGIC, VERSION, 1))
        }
    })
    .expect("match");
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].0.path, "/virtio_mmio@a000200");
}

#[test]
fn driver_without_device_id_keeps_the_first_compatible_node() {
    let devices = vec![
        device("/virtio_mmio@a000000", 0x0a00_0000),
        device("/virtio_mmio@a000200", 0x0a00_0200),
    ];
    let drivers = vec![driver(None)];
    let matched = match_drivers(&devices, &drivers, |candidate| {
        identity(&registers(MAGIC, VERSION, 1)).map(|found| Identity {
            device_id: if candidate.path.ends_with("a000000") {
                0
            } else {
                1
            },
            ..found
        })
    })
    .expect("match");
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].0.path, "/virtio_mmio@a000000");
}
