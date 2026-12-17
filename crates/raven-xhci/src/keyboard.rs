// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Bounded boot-keyboard discovery: direct device or one USB 2 hub tier.
//!
//! The USB core parses descriptors; this layer binds its requests to xHCI slots. Hub port
//! power/reset/status follows USB 2 chapter 11 and BSD hub exploration. Alternate zero keeps
//! high-speed hubs in single-TT mode. Nested and SuperSpeed hubs are reported, not misbound.

use crate::{ControlDirection, Controller, Seam, XhciError};
use alloc::format;
use alloc::string::{String, ToString};
use raven_usb_core::descriptor::{Configuration, DeviceDescriptor, Direction, TransferType};
use raven_usb_core::{
    AddressPool, ControlError, ControlTransport, Enumerator, SetupPacket, UsbError,
};
use raven_usb_hid::parse_hid_descriptor;

/// Descriptor-selected boot keyboard and its physical attachment.
#[derive(Clone, Copy, Debug)]
pub struct KeyboardBinding {
    /// xHCI slot.
    pub slot: u8,
    /// Physical root port.
    pub root_port: u8,
    /// Parent hub slot; zero for a direct keyboard.
    pub hub_slot: u8,
    /// Parent hub downstream port.
    pub hub_port: u8,
    /// USB device identity.
    pub device: DeviceDescriptor,
    /// Number of interfaces in the selected configuration.
    pub interfaces: usize,
    /// Boot-keyboard interface number.
    pub interface: u8,
    /// Interrupt IN endpoint address.
    pub endpoint: u8,
    /// HID report descriptor length.
    pub report_length: u16,
    /// Interrupt endpoint maximum packet size.
    pub max_packet: u16,
    /// USB bInterval.
    pub interval: u8,
}

impl KeyboardBinding {
    /// Check the attachment, preserving a keyboard completion arriving during hub control traffic.
    ///
    /// # Errors
    /// Returns a controller or hub-status transfer error.
    pub fn connected<S: Seam>(&self, controller: &mut Controller<S>) -> Result<bool, String> {
        if !controller
            .port_connected(self.root_port)
            .map_err(|e| e.to_string())?
        {
            return Ok(false);
        }
        if self.hub_slot == 0 {
            return Ok(true);
        }
        controller
            .select_device(self.hub_slot)
            .map_err(|e| e.to_string())?;
        let status = port_status(controller, self.hub_port);
        let restored = controller
            .select_device(self.slot)
            .map_err(|e| e.to_string());
        restored?;
        Ok(status? & 3 == 3)
    }

    /// Rewrite interface-recipient HID requests from the transport-independent boot model.
    #[must_use]
    pub fn hid_setup(&self, mut setup: raven_usb_hid::SetupPacket) -> raven_usb_hid::SetupPacket {
        if setup.request_type & 0x1f == 1 {
            setup.index = u16::from(self.interface);
        }
        setup
    }
}

fn binding(
    controller: &Controller<impl Seam>,
    enumerator: &Enumerator,
    hub_slot: u8,
    hub_port: u8,
) -> Option<KeyboardBinding> {
    let configuration = enumerator.configuration()?;
    let (interface, endpoint, report_length) = select_boot_keyboard(configuration)?;
    Some(KeyboardBinding {
        slot: controller.slot(),
        root_port: controller.port(),
        hub_slot,
        hub_port,
        device: *enumerator.device()?,
        interfaces: configuration.interfaces.len(),
        interface,
        endpoint: endpoint.0,
        max_packet: endpoint.1,
        interval: endpoint.2,
        report_length,
    })
}

fn select_boot_keyboard(configuration: &Configuration) -> Option<(u8, (u8, u16, u8), u16)> {
    configuration.interfaces.iter().find_map(|interface| {
        let d = &interface.descriptor;
        // The report decoder and SET_PROTOCOL path support boot keyboards, not arbitrary HID.
        if d.class != 3 || d.subclass != 1 || d.protocol != 1 || d.alternate != 0 {
            return None;
        }
        let report = interface
            .class_specific
            .iter()
            .find_map(|raw| parse_hid_descriptor(raw).ok().map(|hid| hid.report_length))?;
        if report == 0 || report > 4096 {
            return None;
        }
        let ep = interface.endpoints.iter().find(|ep| {
            ep.address.direction == Direction::In
                && ep.transfer_type() == Some(TransferType::Interrupt)
                && ep.max_packet_size >= 8
        })?;
        Some((
            d.number,
            (ep.address.to_byte(), ep.max_packet_size, ep.interval),
            report,
        ))
    })
}

struct Adapter<'a, S: Seam>(&'a mut Controller<S>);

impl<S: Seam> ControlTransport for Adapter<'_, S> {
    fn control(&mut self, setup: SetupPacket, data: &mut [u8]) -> Result<usize, UsbError> {
        if data.len() != usize::from(setup.length) {
            return Err(UsbError::Control(ControlError::LengthMismatch {
                expected: usize::from(setup.length),
                got: data.len(),
            }));
        }
        // Address Device assigned the real USB address; never send SET_ADDRESS again.
        if setup.is_standard() && setup.request == 5 {
            return Ok(0);
        }
        let direction = if setup.request_type & 0x80 != 0 {
            ControlDirection::In
        } else if data.is_empty() {
            ControlDirection::NoData
        } else {
            ControlDirection::Out
        };
        self.0
            .control(setup.to_bytes(), data, direction)
            .map_err(|error| {
                UsbError::Control(if error == XhciError::Completion(6) {
                    ControlError::Stall
                } else {
                    ControlError::Transport
                })
            })
    }
}

fn enumerate<S: Seam>(
    controller: &mut Controller<S>,
    pool: &mut AddressPool,
    log: &mut impl FnMut(&str),
) -> Result<Enumerator, String> {
    // Learn full-speed EP0 MPS with the standard eight-byte first read. The controller
    // evaluates that MPS before the core requests all 18 bytes (which may span packets).
    let mut first = [0; 8];
    let got = controller
        .control(
            [0x80, 6, 0, 1, 0, 0, 8, 0],
            &mut first,
            ControlDirection::In,
        )
        .map_err(|e| format!("device header slot={}: {e}", controller.slot()))?;
    if got != 8 {
        return Err("short device header".into());
    }
    let mut enumerator = Enumerator::new();
    enumerator
        .enumerate(&mut Adapter(controller), pool)
        .map_err(|e| e.to_string())?;
    let d = enumerator.device().ok_or("no device descriptor")?;
    let c = enumerator.configuration().ok_or("no configuration")?;
    log(&format!(
        "device slot={} vendor={:#06x} product={:#06x} class={} configs={} interfaces={}",
        controller.slot(),
        d.vendor_id,
        d.product_id,
        d.class,
        d.num_configurations,
        c.interfaces.len()
    ));
    for interface in &c.interfaces {
        let i = &interface.descriptor;
        log(&format!(
            "interface={} alternate={} class={} subclass={} protocol={} endpoints={}",
            i.number,
            i.alternate,
            i.class,
            i.subclass,
            i.protocol,
            interface.endpoints.len()
        ));
    }
    Ok(enumerator)
}

/// Discover a keyboard on the already addressed root device.
///
/// Empty hub ports are polled (no controller resets). Unsupported non-keyboard children are
/// disabled and ignored until a connection change. Device banks are reused only after Disable Slot.
///
/// # Errors
/// Returns a descriptive topology/control failure, including unsupported direct devices.
pub fn discover<S: Seam>(
    controller: &mut Controller<S>,
    mut log: impl FnMut(&str),
) -> Result<KeyboardBinding, String> {
    let mut pool = AddressPool::new();
    let root = enumerate(controller, &mut pool, &mut log)?;
    if let Some(keyboard) = binding(controller, &root, 0, 0) {
        return Ok(keyboard);
    }
    let descriptor = *root.device().ok_or("no device descriptor")?;
    let is_hub = descriptor.class == 9
        || root
            .configuration()
            .is_some_and(|c| c.interfaces.iter().any(|i| i.descriptor.class == 9));
    if !is_hub {
        return Err("device has no supported boot-keyboard interface".into());
    }
    if controller.speed() > 3 {
        return Err("SuperSpeed hub discovery is not supported".into());
    }

    let hub_slot = controller.slot();
    let root_port = controller.port();
    let mut header = [0; 7];
    let setup = SetupPacket {
        request_type: 0xa0,
        request: 6,
        value: 0x2900,
        index: 0,
        length: 7,
    };
    let got = Adapter(controller)
        .control(setup, &mut header)
        .map_err(|e| e.to_string())?;
    let hub = HubDescriptor::parse(&header[..got])?;
    controller
        .configure_hub(
            hub.ports,
            if controller.speed() == 3 {
                hub.tt_think
            } else {
                0
            },
        )
        .map_err(|e| format!("configure hub: {e}"))?;
    let topology = controller.topology();
    log(&format!(
        "USB2 hub slot={hub_slot} ports={} single-TT think={}",
        hub.ports, hub.tt_think
    ));
    for port in 1..=hub.ports {
        port_feature(controller, port, 3, 8)?;
    } // PORT_POWER
    controller.delay_ms(u32::from(hub.power_good) * 2 + 100);
    let mut seen = 0u16;
    loop {
        if !controller
            .port_connected(root_port)
            .map_err(|e| e.to_string())?
        {
            return Err("hub disconnected".into());
        }
        for port in 1..=hub.ports {
            controller
                .select_device(hub_slot)
                .map_err(|e| e.to_string())?;
            let status = port_status(controller, port)?;
            let bit = 1u16 << (port - 1);
            if status & 1 == 0 {
                seen &= !bit;
                clear_changes(controller, port, status)?;
                continue;
            }
            if status & (1 << 16) != 0 {
                seen &= !bit;
            }
            clear_changes(controller, port, status)?;
            if seen & bit != 0 {
                continue;
            }
            seen |= bit;
            // Debounce connection before issuing reset; do not address an over-current port.
            controller.delay_ms(100);
            if port_status(controller, port)? & 0x9 != 1 {
                continue;
            }
            port_feature(controller, port, 3, 4)?; // PORT_RESET
            let mut ready = None;
            for _ in 0..100 {
                controller.delay_ms(10);
                let status = port_status(controller, port)?;
                if status & 1 == 0 {
                    break;
                }
                if status & 0x13 == 3 && status & (1 << 20) != 0 {
                    ready = Some(status);
                    break;
                }
            }
            let Some(status) = ready else {
                log(&format!("hub port={port} reset failed"));
                continue;
            };
            clear_changes(controller, port, status)?;
            controller.delay_ms(10); // USB reset recovery.
            let speed = if status & (1 << 9) != 0 {
                2
            } else if status & (1 << 10) != 0 {
                3
            } else {
                1
            };
            let child = controller.enable_slot().map_err(|e| e.to_string())?;
            let location = topology
                .child(hub_slot, port, speed)
                .map_err(|e| e.to_string())?;
            log(&format!(
                "hub port={port} child slot={child} speed={speed} route={:#x} tt={}:{}",
                location.route, location.tt_slot, location.tt_port
            ));
            let result =
                controller.address_routed_device(child, location, if speed == 3 { 64 } else { 8 });
            if let Err(error) = result {
                controller.disable_slot(child).map_err(|e| e.to_string())?;
                log(&format!("hub port={port} address failed: {error}"));
                continue;
            }
            match enumerate(controller, &mut pool, &mut log) {
                Ok(mut enumerator) => {
                    if let Some(keyboard) = binding(controller, &enumerator, hub_slot, port) {
                        return Ok(keyboard);
                    }
                    log(&format!(
                        "hub port={port}: no boot keyboard (nested hubs unsupported)"
                    ));
                    enumerator.release(&mut pool).map_err(|e| e.to_string())?;
                }
                Err(error) => log(&format!("hub port={port} enumeration failed: {error}")),
            }
            controller.disable_slot(child).map_err(|e| e.to_string())?;
        }
        controller.delay_ms(250);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HubDescriptor {
    ports: u8,
    tt_think: u8,
    power_good: u8,
}

impl HubDescriptor {
    fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 7 || bytes[0] < 9 || bytes[1] != 0x29 || bytes[2] == 0 || bytes[2] > 15 {
            return Err("invalid/unsupported USB2 hub descriptor".into());
        }
        Ok(Self {
            ports: bytes[2],
            tt_think: (bytes[3] >> 5) & 3,
            power_good: bytes[5],
        })
    }
}

fn port_feature<S: Seam>(
    controller: &mut Controller<S>,
    port: u8,
    request: u8,
    feature: u16,
) -> Result<(), String> {
    controller
        .control_no_data(
            SetupPacket {
                request_type: 0x23,
                request,
                value: feature,
                index: u16::from(port),
                length: 0,
            }
            .to_bytes(),
        )
        .map_err(|e| e.to_string())
}

fn port_status<S: Seam>(controller: &mut Controller<S>, port: u8) -> Result<u32, String> {
    let mut bytes = [0; 4];
    let got = controller
        .control(
            SetupPacket {
                request_type: 0xa3,
                request: 0,
                value: 0,
                index: u16::from(port),
                length: 4,
            }
            .to_bytes(),
            &mut bytes,
            ControlDirection::In,
        )
        .map_err(|e| format!("hub port={port} status: {e}"))?;
    if got != 4 {
        return Err("short hub port status".into());
    }
    Ok(u32::from_le_bytes(bytes))
}

fn clear_changes<S: Seam>(
    controller: &mut Controller<S>,
    port: u8,
    status: u32,
) -> Result<(), String> {
    for change in 16..=20 {
        if status & (1 << change) != 0 {
            port_feature(controller, port, 1, change)?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "keyboard_ut.rs"]
mod tests;
