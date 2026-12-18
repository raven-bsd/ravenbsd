// SPDX-License-Identifier: BSD-3-Clause AND BSD-2-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// PCI ranges decoding adapted from NetBSD bcm2838_pcie.c, bcmstb_config:
// Copyright (c) 2020 The NetBSD Foundation, Inc.
// All rights reserved.
//
// This code is derived from software contributed to The NetBSD Foundation
// by Michael van Elst
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions
// are met:
// 1. Redistributions of source code must retain the above copyright
//    notice, this list of conditions and the following disclaimer.
// 2. Redistributions in binary form must reproduce the above copyright
//    notice, this list of conditions and the following disclaimer in the
//    documentation and/or other materials provided with the distribution.
//
// THIS SOFTWARE IS PROVIDED BY THE NETBSD FOUNDATION, INC. AND CONTRIBUTORS
// ``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
// TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR
// PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE FOUNDATION OR CONTRIBUTORS
// BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
// CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
// SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
// INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
// CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
// ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
// POSSIBILITY OF SUCH DAMAGE.

//! Device DMA ranges selected from translated MMIO resources.
//! NetBSD dev/fdt/fdtbus.c fdt_get_dma_tag retains the bus range list.

extern crate alloc;
use super::dma_range::DmaRange;
use crate::fdt::{Fdt, Node, translate_address};
use alloc::vec::Vec;

/// None: no device/declaration; empty: explicit identity; Err: invalid declaration.
pub fn device_dma_ranges(fdt: &Fdt<'_>, phys: u64, len: u64) -> Result<Option<Vec<DmaRange>>, ()> {
    let end = phys.checked_add(len).filter(|_| len != 0).ok_or(())?;
    let root = fdt.root().ok_or(())?;
    let Some(node) = matching_node(root, phys, end, 0)? else {
        return Ok(None);
    };
    // Both the host controller's registers and its child BAR apertures belong
    // to this PCI DMA domain. Mapping a BAR must not discard that association.
    let mut bus = if is_pci(node) {
        Some(node)
    } else {
        node.parent()
    };
    while let Some(node) = bus {
        if let Some(value) = node.property("dma-ranges") {
            return parse_ranges(node, value).map(Some);
        }
        bus = node.parent();
    }
    Ok(None)
}

fn matching_node<'a>(
    node: Node<'a>,
    phys: u64,
    end: u64,
    depth: usize,
) -> Result<Option<Node<'a>>, ()> {
    if depth > 64 {
        return Err(());
    }
    // Prefer a leaf resource over a containing bus aperture.
    for child in node.children() {
        if let Some(found) = matching_node(child, phys, end, depth.saturating_add(1))? {
            return Ok(Some(found));
        }
    }
    for (base, size) in node.reg_translated() {
        let Some(reg_end) = base.checked_add(size) else {
            continue;
        };
        let Some(rounded_end) = reg_end.checked_add(4095).map(|v| v & !4095) else {
            continue;
        };
        if size != 0 && phys >= base & !4095 && end <= rounded_end {
            return Ok(Some(node));
        }
    }
    if is_pci(node) && pci_aperture_contains(node, phys, end)? {
        return Ok(Some(node));
    }
    Ok(None)
}

fn is_pci(node: Node<'_>) -> bool {
    node.property_str("device_type") == Some("pci") || node.compatible_with("brcm,bcm2711-pcie")
}

fn pci_aperture_contains(node: Node<'_>, phys: u64, end: u64) -> Result<bool, ()> {
    let Some(value) = node.property("ranges") else {
        return Ok(false);
    };
    if value.is_empty() {
        return Ok(false);
    }
    let parent = node.parent().ok_or(())?.address_cells();
    let size = node.size_cells();
    if node.address_cells() != 3 || !(1..=2).contains(&parent) || !(1..=2).contains(&size) {
        return Err(());
    }
    let stride = parent
        .checked_add(3)
        .and_then(|cells| cells.checked_add(size))
        .and_then(|cells| cells.checked_mul(4))
        .ok_or(())? as usize;
    if !value.len().is_multiple_of(stride) {
        return Err(());
    }
    let mut cells = node.cells("ranges", 4);
    let mut found = false;
    for _ in value.chunks_exact(stride) {
        let flags = cells.next().ok_or(())?;
        let child_base = read_cells(&mut cells, 2)?;
        let parent_base = read_cells(&mut cells, parent)?;
        let length = read_cells(&mut cells, size)?;
        // Only memory BARs are mapped through MMIO_CREATE, never config/IO.
        if !matches!((flags >> 24) & 3, 2 | 3) || length == 0 {
            continue;
        }
        child_base.checked_add(length).ok_or(())?;
        let last = parent_base
            .checked_add(length.checked_sub(1).ok_or(())?)
            .ok_or(())?;
        let base = translate_address(&node, parent_base).ok_or(())?;
        let limit = base.checked_add(length).ok_or(())?;
        if translate_address(&node, last) != limit.checked_sub(1) {
            return Err(());
        }
        found |= phys >= base && end <= limit;
    }
    Ok(found)
}

fn parse_ranges(node: Node<'_>, value: &[u8]) -> Result<Vec<DmaRange>, ()> {
    let mut ranges = Vec::new();
    if value.is_empty() {
        return Ok(ranges);
    }
    let child = node.address_cells();
    let parent = node.parent().map_or(2, |p| p.address_cells());
    let size = node.size_cells();
    let pci = node.property_str("device_type") == Some("pci")
        || node.compatible_with("brcm,bcm2711-pcie");
    if child == 0
        || child > 3
        || (child == 3 && !pci)
        || parent == 0
        || parent > 2
        || size == 0
        || size > 2
    {
        return Err(());
    }
    let stride = child
        .checked_add(parent)
        .and_then(|v| v.checked_add(size))
        .and_then(|v| v.checked_mul(4))
        .ok_or(())? as usize;
    if !value.len().is_multiple_of(stride) {
        return Err(());
    }
    let mut cells = node.cells("dma-ranges", 4);
    for _ in value.chunks_exact(stride) {
        if child == 3 {
            // PCI phys.hi carries address-space flags, not address bits.
            let _flags = cells.next().ok_or(())?;
        }
        let bus = read_cells(&mut cells, child.min(2))?;
        let cpu = read_cells(&mut cells, parent)?;
        let len = read_cells(&mut cells, size)?;
        if len != 0 {
            ranges.push(DmaRange::new(cpu, bus, len).ok_or(())?);
        }
    }
    // A nonempty declaration with no usable ranges is not identity.
    if ranges.is_empty() {
        return Err(());
    }
    Ok(ranges)
}

fn read_cells(cells: &mut impl Iterator<Item = u64>, count: u32) -> Result<u64, ()> {
    let mut value = 0u64;
    for _ in 0..count {
        value = value
            .checked_shl(32)
            .and_then(|v| v.checked_add(cells.next()?))
            .ok_or(())?;
    }
    Ok(value)
}
