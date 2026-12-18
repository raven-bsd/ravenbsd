// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{Error, Fdt};

/// Firmware release words indexed by the BCM2711 CPU's MPIDR Aff0. The boot
/// CPU does not need a release word. Missing or disabled CPUs have no slot.
/// A supplied word must be in the firmware's FDT memory reservation block.
pub fn pi4_spin_table(fdt: &Fdt<'_>) -> Result<[Option<u64>; 4], Error> {
    let mut slots = [None; 4];
    let Some(cpus) = fdt.find_node("/cpus") else {
        return Ok(slots);
    };
    if !fdt.root().is_some_and(|root| {
        root.compatible_with("brcm,bcm2711") || root.compatible_with("raspberrypi,4-model-b")
    }) {
        return Ok(slots);
    }
    let address_cells = cpus.address_cells();
    if !(1..=2).contains(&address_cells) || cpus.size_cells() != 0 {
        return Err(Error::BadProperty);
    }
    for node in cpus.children() {
        if node.property_str("device_type") != Some("cpu")
            || !matches!(node.property_str("status"), None | Some("okay" | "ok"))
        {
            continue;
        }
        let mut reg = node
            .reg_checked(address_cells, 0)
            .map_err(|_| Error::BadProperty)?;
        let (mpidr, _) = reg.next().ok_or(Error::BadProperty)?;
        if reg.next().is_some() || mpidr >= slots.len() as u64 {
            return Err(Error::BadProperty);
        }
        if mpidr == 0 {
            continue;
        }
        if node.property_str("enable-method") != Some("spin-table") {
            return Err(Error::BadProperty);
        }
        let address = node
            .u64_property("cpu-release-addr")
            .ok_or(Error::BadProperty)?;
        let end = address.checked_add(8).ok_or(Error::BadAddress)?;
        if address == 0
            || !address.is_multiple_of(8)
            || !fdt.reservations().any(|(base, len)| {
                base <= address && base.checked_add(len).is_some_and(|limit| end <= limit)
            })
        {
            return Err(Error::BadAddress);
        }
        if slots.contains(&Some(address)) {
            return Err(Error::BadProperty);
        }
        let slot = slots.get_mut(mpidr as usize).ok_or(Error::BadProperty)?;
        if slot.replace(address).is_some() {
            return Err(Error::BadProperty);
        }
    }
    Ok(slots)
}
