// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Input-context encoding for Address Device and Configure Endpoint.
//!
//! The structures follow the xHCI 1.1 input context: one input-control context stride followed by
//! 32 device contexts whose size is 32 or 64 bytes (`HCCPARAMS1.CSZ`). Slot topology includes
//! downstream routes and USB 2 transaction translators. The base interrupt encoder uses DCI 3;
//! the controller relocates it to the descriptor-selected endpoint. Encoding is host-tested.

use crate::error::XhciError;

/// USB location and USB 2 transaction-translator information for a slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotTopology {
    /// Physical xHCI root port, also for downstream devices.
    pub root_port: u8,
    /// xHCI speed ID (1 full, 2 low, 3 high).
    pub speed: u8,
    /// Five downstream port nibbles.
    pub route: u32,
    /// High-speed hub slot supplying the translator, or zero.
    pub tt_slot: u8,
    /// Port on that high-speed hub, or zero.
    pub tt_port: u8,
    /// Multi-TT mode (only when the hub's selected alternate enables it).
    pub multi_tt: bool,
    /// Downstream port count, zero for non-hubs.
    pub hub_ports: u8,
    /// Hub TT think-time encoding from wHubCharacteristics.
    pub tt_think: u8,
}

impl SlotTopology {
    /// Number of downstream port nibbles already used.
    ///
    /// # Errors
    /// Returns Unsupported for a route with holes or bits outside xHCI's 20-bit field.
    pub fn depth(self) -> Result<usize, XhciError> {
        if self.route > 0xfffff {
            return Err(XhciError::Unsupported);
        }
        let mut route = self.route;
        let mut depth = 0;
        while route != 0 {
            if route & 15 == 0 {
                return Err(XhciError::Unsupported);
            }
            depth += 1;
            route >>= 4;
        }
        Ok(depth)
    }

    /// Child of a USB 2 hub, retaining the root port and nearest high-speed translator.
    ///
    /// # Errors
    /// Returns Unsupported for a full route, invalid port or unsupported speed transition.
    pub fn child(self, parent_slot: u8, port: u8, speed: u8) -> Result<Self, XhciError> {
        let depth = self.depth()?;
        if depth >= 5
            || self.root_port == 0
            || port == 0
            || port > self.hub_ports
            || port > 15
            || parent_slot == 0
            || !(1..=3).contains(&speed)
            || (speed == 3 && self.speed != 3)
        {
            return Err(XhciError::Unsupported);
        }
        let (tt_slot, tt_port, multi_tt) = if speed == 3 {
            (0, 0, false)
        } else if self.speed == 3 {
            (parent_slot, port, self.multi_tt)
        } else {
            // Full-speed hubs do not provide a translator: keep the original HS hub/port.
            (self.tt_slot, self.tt_port, self.multi_tt)
        };
        Ok(Self {
            root_port: self.root_port,
            speed,
            route: self.route | (u32::from(port) << (depth * 4)),
            tt_slot,
            tt_port,
            multi_tt,
            ..Self::default()
        })
    }
}

/// Apply topology to an already encoded input context without changing endpoint entries.
///
/// # Errors
/// Returns Length for a short buffer or Unsupported for invalid topology.
pub fn encode_topology(
    stride: usize,
    topology: SlotTopology,
    out: &mut [u8],
) -> Result<(), XhciError> {
    if !matches!(stride, 32 | 64) || out.len() < input_context_size(stride) {
        return Err(XhciError::Length);
    }
    if topology.root_port == 0 || topology.route > 0xfffff || topology.tt_think > 3 {
        return Err(XhciError::Unsupported);
    }
    topology.depth()?;
    let old = u32::from_le_bytes(out[stride..stride + 4].try_into().unwrap());
    put_u32(
        out,
        stride,
        (old & (0x1f << 27))
            | topology.route
            | (u32::from(topology.speed) << 20)
            | (u32::from(topology.multi_tt) << 25)
            | (u32::from(topology.hub_ports != 0 && topology.speed == 3) << 26),
    )?;
    put_u32(
        out,
        stride + 4,
        (u32::from(topology.root_port) << 16) | (u32::from(topology.hub_ports) << 24),
    )?;
    put_u32(
        out,
        stride + 8,
        u32::from(topology.tt_slot)
            | (u32::from(topology.tt_port) << 8)
            | (u32::from(topology.tt_think) << 16),
    )
}

/// Largest input context: 33 64-byte context strides (including input control).
pub const MAX_INPUT_CONTEXT: usize = 33 * 64;

/// Device context size from `HCCPARAMS1.CSZ`.
#[must_use]
pub const fn context_size(csz: bool) -> usize {
    if csz { 64 } else { 32 }
}

/// Input context size for `context_size`.
#[must_use]
pub const fn input_context_size(context_size: usize) -> usize {
    33 * context_size
}

fn put_u32(out: &mut [u8], offset: usize, value: u32) -> Result<(), XhciError> {
    let end = offset.checked_add(4).ok_or(XhciError::Length)?;
    let slot = out.get_mut(offset..end).ok_or(XhciError::Length)?;
    slot.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn put_u64(out: &mut [u8], offset: usize, value: u64) -> Result<(), XhciError> {
    let end = offset.checked_add(8).ok_or(XhciError::Length)?;
    let slot = out.get_mut(offset..end).ok_or(XhciError::Length)?;
    slot.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

/// Encode the Address Device input context.
///
/// `ep0_bus` is the device-visible address of the EP0 transfer ring; `max_packet` is the initial
/// control endpoint packet size (8 for a full-speed device until its descriptor is read).
///
/// # Errors
///
/// Returns [`XhciError::Length`] for an invalid context size or a short output buffer.
pub fn encode_address_input(
    context_size: usize,
    port: u8,
    speed: u8,
    ep0_bus: u64,
    max_packet: u16,
    out: &mut [u8],
) -> Result<(), XhciError> {
    encode_slot_and_ep0(context_size, port, speed, ep0_bus, max_packet, 1, 0x3, out)
}

/// Encode the Configure Endpoint input context for the interrupt IN endpoint (DCI 3).
///
/// # Errors
///
/// Returns [`XhciError::Length`] for an invalid context size or a short output buffer.
// The eight inputs are the two bus addresses, the slot/port/speed, packet/interval and output;
// grouping them in a struct would only move the same arguments to a temporary.
#[allow(clippy::too_many_arguments)]
pub fn encode_configure_input(
    context_size: usize,
    port: u8,
    speed: u8,
    ep0_bus: u64,
    ep1_bus: u64,
    max_packet: u16,
    interval: u8,
    out: &mut [u8],
) -> Result<(), XhciError> {
    encode_slot_and_ep0(context_size, port, speed, ep0_bus, max_packet, 3, 0x9, out)?;
    let ep1 = 4 * context_size;
    // xHCI periodic intervals are exponents in microframes, not USB bInterval bytes.
    let interval = match speed {
        1 | 2 => {
            let microframes = u32::from(interval.max(1)) * 8;
            (31 - microframes.leading_zeros()).clamp(3, 10)
        }
        _ => u32::from(interval.clamp(1, 16) - 1),
    };
    put_u32(out, ep1, interval << 16)?;
    // CErr 3, EP Type 7 (Interrupt IN), max packet size in the upper half.
    put_u32(
        out,
        ep1 + 4,
        (3 << 1) | (7 << 3) | (u32::from(max_packet) << 16),
    )?;
    put_u64(out, ep1 + 8, ep1_bus | 1)?;
    // Periodic bandwidth accounting requires Max ESIT Payload, also for FS/LS behind a TT.
    // One transaction per interval is sufficient for the boot-keyboard path.
    put_u32(
        out,
        ep1 + 16,
        u32::from(max_packet) | (u32::from(max_packet) << 16),
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn encode_slot_and_ep0(
    context_size: usize,
    port: u8,
    speed: u8,
    ep0_bus: u64,
    max_packet: u16,
    entries: u32,
    add_flags: u32,
    out: &mut [u8],
) -> Result<(), XhciError> {
    if context_size != 32 && context_size != 64 {
        return Err(XhciError::Length);
    }
    let needed = input_context_size(context_size);
    if out.len() < needed {
        return Err(XhciError::Length);
    }
    out.fill(0);
    put_u32(out, 4, add_flags)?;

    let slot = context_size;
    put_u32(out, slot, (entries << 27) | (u32::from(speed & 0x0f) << 20))?;
    put_u32(out, slot + 4, u32::from(port) << 16)?;

    let ep0 = 2 * context_size;
    put_u32(
        out,
        ep0 + 4,
        (3 << 1) | (4 << 3) | (u32::from(max_packet) << 16),
    )?;
    put_u64(out, ep0 + 8, ep0_bus | 1)?;
    put_u32(out, ep0 + 16, 8)?;
    Ok(())
}

#[cfg(test)]
#[path = "context_ut.rs"]
mod tests;
