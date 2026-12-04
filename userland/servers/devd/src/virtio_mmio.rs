// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! virtio-MMIO identity discovery for `devd`.
//!
//! A `virtio,mmio` device tree node only describes a transport slot; it does not say which
//! virtio device is connected to it. The registers at offset 0 carry the identity: `MagicValue`
//! `0x74726976`, a transport `Version`, and the `DeviceID` (`0` means no device). `devd` scans
//! every compatible node, reads the identity page, and binds the driver to the node whose
//! `DeviceID` is the driver manifest's requested ID. The donor probe is FreeBSD
//! `sys/dev/virtio/mmio/virtio_mmio.c` `vtmmio_probe` and NetBSD
//! `sys/dev/virtio/virtio_mmio.c` `virtio_mmio_common_attach` (both BSD-2-Clause, read for
//! behaviour; this module is original Rust).

use alloc::vec::Vec;

use crate::dtb::DeviceSpec;
use crate::platform::PlatformError;

/// The only `compatible` string this discovery binds.
pub const COMPATIBLE: &str = "virtio,mmio";

/// `MagicValue` in native register order ("virt" little-endian).
pub const MAGIC: u32 = 0x7472_6976;

/// The modern virtio-mmio transport version.
pub const VERSION: u32 = 2;

/// `MagicValue` register offset.
pub const MAGIC_VALUE: usize = 0x000;
/// `Version` register offset.
pub const VERSION_REG: usize = 0x004;
/// `DeviceID` register offset.
pub const DEVICE_ID: usize = 0x008;
/// `DeviceFeatures` register offset.
pub const DEVICE_FEATURES: usize = 0x010;
/// `Status` register offset.
pub const STATUS: usize = 0x070;

/// One identity page is enough for every register this probe reads.
pub const IDENTITY_PAGE: usize = 4096;

/// The identity registers read from one virtio-mmio slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    /// `MagicValue`.
    pub magic: u32,
    /// Transport version.
    pub version: u32,
    /// Virtio device type; `0` is an empty slot.
    pub device_id: u32,
    /// Device feature word 0 at probe time.
    pub features: u32,
    /// Low byte of `Status`, which must be zero before the driver is attached.
    pub status: u32,
}

impl Identity {
    /// Read the identity registers through `read`, returning `None` when a read fails.
    pub fn read(mut read: impl FnMut(usize) -> Option<u32>) -> Option<Self> {
        Some(Self {
            magic: read(MAGIC_VALUE)?,
            version: read(VERSION_REG)?,
            device_id: read(DEVICE_ID)?,
            features: read(DEVICE_FEATURES)?,
            status: read(STATUS)? & 0xff,
        })
    }

    /// True when this is a modern transport carrying the requested device.
    #[must_use]
    pub const fn matches(&self, requested: u32) -> bool {
        requested != 0
            && self.magic == MAGIC
            && self.version == VERSION
            && self.device_id == requested
    }
}

/// Select the node whose `DeviceID` is `requested`.
///
/// Every `virtio,mmio` node is probed in tree order; a zero/foreign device is skipped and the
/// scan stops at the first matching node. A node that cannot be probed is skipped as well.
pub fn select<F>(devices: &[DeviceSpec], requested: u32, mut probe: F) -> Option<&DeviceSpec>
where
    F: FnMut(&DeviceSpec) -> Option<Identity>,
{
    devices.iter().find(|device| {
        device.compatibles.iter().any(|value| value == COMPATIBLE)
            && probe(device).is_some_and(|identity| identity.matches(requested))
    })
}

/// Match platform drivers to devices.
///
/// A driver that declares `device_id=N` binds the node whose virtio identity carries that ID; a
/// driver without it keeps the compatible-string first-node rule. Drivers without a
/// `compatible` string are PCI entries and are ignored here.
pub fn match_drivers<'a, F>(
    devices: &'a [DeviceSpec],
    drivers: &'a [raven_proto_dev::DriverSpec],
    mut probe: F,
) -> Result<Vec<(&'a DeviceSpec, &'a raven_proto_dev::DriverSpec)>, PlatformError>
where
    F: FnMut(&DeviceSpec) -> Option<Identity>,
{
    let mut matched = Vec::new();
    for driver in drivers {
        let Some(compatible) = driver.compatible.as_deref() else {
            continue;
        };
        let requested = crate::platform::parse_args(&driver.args)?.device_id;
        let found = match requested {
            Some(id) => select(devices, id, &mut probe),
            None => devices
                .iter()
                .find(|device| device.compatibles.iter().any(|value| value == compatible)),
        };
        if let Some(device) = found {
            matched.push((device, driver));
        }
    }
    Ok(matched)
}

#[cfg(test)]
#[path = "virtio_mmio_ut.rs"]
mod tests;
