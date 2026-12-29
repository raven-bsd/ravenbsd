// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Bounded boot-keyboard discovery through a USB 2 hub tree.
//!
//! The USB core parses descriptors; this layer binds its requests to xHCI slots. Hub port
//! power/reset/status follows USB 2 chapter 11 and BSD hub exploration. Alternate zero keeps
//! high-speed hubs in single-TT mode. Five route nibbles and the controller's eight private
//! device banks bound discovery. SuperSpeed hubs remain unsupported.

use crate::context::SlotTopology;
use crate::controller::MAX_DEVICES;
use crate::{ControlDirection, Controller, Seam, XhciError};
use alloc::format;
use alloc::string::{String, ToString};
use raven_usb_core::descriptor::{Configuration, DeviceDescriptor, Direction, TransferType};
use raven_usb_core::{
    AddressPool, ControlError, ControlTransport, Enumerator, SetupPacket, UsbError,
};
use raven_usb_hid::parse_hid_descriptor;

const MAX_HUB_DEPTH: usize = 5;
const MAX_HUBS: usize = MAX_DEVICES - 1; // Reserve a device bank for a keyboard/probe.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct HubLink {
    slot: u8,
    port: u8,
}

/// Root-to-leaf attachments. Check upstream links before issuing requests to a downstream hub.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct HubPath {
    links: [HubLink; MAX_HUB_DEPTH],
    len: usize,
}

impl HubPath {
    fn child(mut self, slot: u8, port: u8) -> Result<Self, String> {
        if self.len == MAX_HUB_DEPTH {
            return Err("USB hub depth exceeds the five-nibble route limit".into());
        }
        self.links[self.len] = HubLink { slot, port };
        self.len += 1;
        Ok(self)
    }

    fn contains(self, link: HubLink) -> bool {
        self.links[..self.len].contains(&link)
    }

    fn connected(
        self,
        mut status: impl FnMut(HubLink) -> Result<u32, String>,
    ) -> Result<bool, String> {
        for &link in &self.links[..self.len] {
            let status = status(link)?;
            // A reattached device or reset port is NOT the addressed child we bound earlier.
            if status & 3 != 3 || status & ((1 << 16) | (1 << 17) | (1 << 20)) != 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[derive(Clone, Copy, Debug)]
struct HubNode {
    slot: u8,
    address: u8,
    topology: SlotTopology,
    path: HubPath,
    seen: u16,
}

struct HubTree {
    nodes: [Option<HubNode>; MAX_HUBS],
}

impl HubTree {
    fn new(root: HubNode) -> Self {
        let mut nodes = [None; MAX_HUBS];
        nodes[0] = Some(root);
        Self { nodes }
    }

    fn insert(&mut self, node: HubNode) -> Result<(), String> {
        if node.path.len >= MAX_HUB_DEPTH {
            return Err("hub has no remaining downstream route nibble".into());
        }
        let free = self
            .nodes
            .iter_mut()
            .find(|node| node.is_none())
            .ok_or("USB hub/device capacity exhausted")?;
        *free = Some(node);
        Ok(())
    }

    /// Hardware disable must succeed before removing state or recycling the virtual address.
    /// Explicit depth ordering is necessary: reused node indices need not be topological.
    fn remove_branch(
        &mut self,
        link: HubLink,
        mut detach: impl FnMut(HubNode) -> Result<(), String>,
    ) -> Result<(), String> {
        for depth in (1..MAX_HUB_DEPTH).rev() {
            for entry in &mut self.nodes {
                if let Some(node) = *entry
                    && node.path.len == depth
                    && node.path.contains(link)
                {
                    detach(node)?;
                    *entry = None;
                }
            }
        }
        Ok(())
    }
}

/// Descriptor-selected boot keyboard and its physical attachment.
#[derive(Clone, Copy, Debug)]
pub struct KeyboardBinding {
    /// xHCI slot.
    pub slot: u8,
    /// Physical root port.
    pub root_port: u8,
    path: HubPath,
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
    /// Number of hubs on the bound attachment path.
    #[must_use]
    pub fn hub_count(&self) -> usize {
        self.path.len
    }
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
        if self.path.len == 0 {
            return Ok(true);
        }
        let connected = self.path.connected(|link| {
            controller
                .select_device(link.slot)
                .map_err(|e| e.to_string())?;
            port_status(controller, link.port)
        });
        let restored = controller
            .select_device(self.slot)
            .map_err(|e| e.to_string());
        restored?;
        connected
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
    path: HubPath,
) -> Option<KeyboardBinding> {
    let configuration = enumerator.configuration()?;
    let (interface, endpoint, report_length) = select_boot_keyboard(configuration)?;
    Some(KeyboardBinding {
        slot: controller.slot(),
        root_port: controller.port(),
        path,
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

/// Enumerate the addressed device before selecting any class driver.
pub fn enumerate<S: Seam>(
    controller: &mut Controller<S>,
    pool: &mut AddressPool,
    trace: bool,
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
    if trace {
        log(&format!(
            "device slot={} vendor={:#06x} product={:#06x} class={} configs={} interfaces={}",
            controller.slot(),
            d.vendor_id,
            d.product_id,
            d.class,
            d.num_configurations,
            c.interfaces.len()
        ));
    }
    if trace {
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
    trace: bool,
    mut log: impl FnMut(&str),
) -> Result<KeyboardBinding, String> {
    let mut bus = Bus::new(controller, trace, &mut log)?;
    loop {
        bus.scan(
            controller,
            trace,
            &mut log,
            |_, device| device.keyboard.is_some(),
            |_| {},
        )?;
        if let Some(keyboard) = bus.devices().find_map(|device| device.keyboard) {
            controller
                .select_device(keyboard.slot)
                .map_err(|e| e.to_string())?;
            return Ok(keyboard);
        }
        if bus.tree.nodes[0].is_none() {
            return Err("device has no supported boot-keyboard interface".into());
        }
        controller.delay_ms(250);
    }
}

/// One configured leaf, retained until its upstream link changes.
pub struct Attachment {
    pub slot: u8,
    pub device: Enumerator,
    pub keyboard: Option<KeyboardBinding>,
    path: HubPath,
}

/// Persistent USB 2 tree. A class binding never terminates hub exploration.
pub struct Bus {
    root_port: u8,
    retry: Option<HubLink>,
    pool: AddressPool,
    tree: HubTree,
    leaves: alloc::vec::Vec<Attachment>,
}

impl Bus {
    pub fn new<S: Seam>(
        controller: &mut Controller<S>,
        trace: bool,
        log: &mut impl FnMut(&str),
    ) -> Result<Self, String> {
        let mut pool = AddressPool::new();
        let root = enumerate(controller, &mut pool, trace, log)?;
        let root_port = controller.port();
        let path = HubPath::default();
        let mut leaves = alloc::vec::Vec::new();
        let tree = if is_hub(&root) {
            HubTree::new(open_hub(controller, &root, path, trace, log)?)
        } else {
            leaves.push(Attachment {
                slot: controller.slot(),
                keyboard: binding(controller, &root, path),
                device: root,
                path,
            });
            HubTree {
                nodes: [None; MAX_HUBS],
            }
        };
        Ok(Self {
            root_port,
            retry: None,
            pool,
            tree,
            leaves,
        })
    }
    pub fn devices(&self) -> impl Iterator<Item = &Attachment> {
        self.leaves.iter()
    }

    /// Re-enumerate just the failed leaf on the next scan. A terminal
    /// interrupt error can leave the hub port connected and enabled.
    /// Direct root devices require root-port recovery by the caller.
    pub fn retry_leaf(&mut self, slot: u8) -> bool {
        let Some(leaf) = self.leaves.iter().find(|leaf| leaf.slot == slot) else {
            return false;
        };
        let Some(link) = leaf.path.links[..leaf.path.len].last() else {
            return false;
        };
        self.retry = Some(*link);
        true
    }

    /// Retain accepted leaves. Notify removal only after the hardware fence.
    pub fn scan<S: Seam>(
        &mut self,
        controller: &mut Controller<S>,
        trace: bool,
        mut log: impl FnMut(&str),
        mut accept: impl FnMut(&mut Controller<S>, &Attachment) -> bool,
        mut removed: impl FnMut(u8),
    ) -> Result<(), String> {
        let root_port = self.root_port;
        let tree = &mut self.tree;
        let pool = &mut self.pool;
        if !controller
            .port_connected(root_port)
            .map_err(|e| e.to_string())?
        {
            return Err("hub disconnected".into());
        }
        // Parents always precede descendants, including when a freed low array index was reused.
        // An unplugged ancestor is removed before we send any requests to its former children.
        for depth in 0..MAX_HUB_DEPTH {
            for index in 0..MAX_HUBS {
                let Some(node) = tree.nodes[index].filter(|node| node.path.len == depth) else {
                    continue;
                };
                for port in 1..=node.topology.hub_ports {
                    controller
                        .select_device(node.slot)
                        .map_err(|e| e.to_string())?;
                    let status = port_status(controller, port)?;
                    let bit = 1u16 << (port - 1);
                    let link = HubLink {
                        slot: node.slot,
                        port,
                    };
                    if self.retry == Some(link)
                        || status & 3 != 3
                        || status & ((1 << 16) | (1 << 17) | (1 << 20)) != 0
                    {
                        while let Some(i) =
                            self.leaves.iter().position(|leaf| leaf.path.contains(link))
                        {
                            let slot = self.leaves[i].slot;
                            log(&format!(
                                "hub slot={} port={port} status={status:#010x} removing slot={slot}",
                                node.slot
                            ));
                            controller.disable_slot(slot).map_err(|e| e.to_string())?;
                            if self
                                .retry
                                .is_some_and(|retry| self.leaves[i].path.contains(retry))
                            {
                                self.retry = None;
                            }
                            removed(slot);
                            self.leaves
                                .swap_remove(i)
                                .device
                                .release(pool)
                                .map_err(|e| e.to_string())?;
                        }
                        tree.remove_branch(link, |removed| {
                            controller
                                .disable_slot(removed.slot)
                                .map_err(|e| e.to_string())?;
                            pool.release(removed.address).map_err(|e| e.to_string())?;
                            if trace {
                                log(&format!("hub slot={} detached", removed.slot));
                            }
                            Ok(())
                        })?;
                        tree.nodes[index].as_mut().unwrap().seen &= !bit;
                    }
                    clear_changes(controller, port, status)?;
                    if status & 1 == 0 {
                        continue;
                    }
                    let seen = &mut tree.nodes[index].as_mut().unwrap().seen;
                    if *seen & bit != 0 {
                        continue;
                    }
                    *seen |= bit;
                    let Some(speed) = reset_child_port(controller, port)? else {
                        log(&format!("hub slot={} port={port} reset failed", node.slot));
                        continue;
                    };
                    let location = node
                        .topology
                        .child(node.slot, port, speed)
                        .map_err(|e| e.to_string())?;
                    let path = node.path.child(node.slot, port)?;
                    let child = controller.enable_slot().map_err(|e| e.to_string())?;
                    if trace {
                        log(&format!(
                            "hub slot={} port={port} child slot={child} speed={speed} route={:#x} tt={}:{}",
                            node.slot, location.route, location.tt_slot, location.tt_port
                        ));
                    }
                    let result = controller.address_routed_device(
                        child,
                        location,
                        if speed == 3 { 64 } else { 8 },
                    );
                    if let Err(error) = result {
                        controller.disable_slot(child).map_err(|e| e.to_string())?;
                        log(&format!(
                            "hub slot={} port={port} address failed: {error}",
                            node.slot
                        ));
                        continue;
                    }
                    match enumerate(controller, pool, trace, &mut log) {
                        Ok(mut enumerator) => {
                            if is_hub(&enumerator) {
                                match open_hub(controller, &enumerator, path, trace, &mut log)
                                    .and_then(|hub| tree.insert(hub))
                                {
                                    Ok(()) => continue, // Keep hub slot, address and independent EP0 alive.
                                    Err(error) => {
                                        log(&format!("hub slot={child} unsupported: {error}"))
                                    }
                                }
                            } else {
                                let leaf = Attachment {
                                    slot: child,
                                    keyboard: binding(controller, &enumerator, path),
                                    device: enumerator,
                                    path,
                                };
                                if accept(controller, &leaf) {
                                    self.leaves.push(leaf);
                                    continue;
                                }
                                enumerator = leaf.device;
                                log(&format!(
                                    "hub slot={} port={port}: no boot keyboard",
                                    node.slot
                                ));
                            }
                            enumerator.release(pool).map_err(|e| e.to_string())?;
                        }
                        Err(error) => log(&format!(
                            "hub slot={} port={port} enumeration failed: {error}",
                            node.slot
                        )),
                    }
                    controller.disable_slot(child).map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(())
    }
}

fn is_hub(enumerator: &Enumerator) -> bool {
    enumerator.device().is_some_and(|device| device.class == 9)
        || enumerator.configuration().is_some_and(|config| {
            config
                .interfaces
                .iter()
                .any(|interface| interface.descriptor.class == 9)
        })
}

fn open_hub<S: Seam>(
    controller: &mut Controller<S>,
    enumerator: &Enumerator,
    path: HubPath,
    trace: bool,
    log: &mut impl FnMut(&str),
) -> Result<HubNode, String> {
    if controller.speed() > 3 {
        return Err("SuperSpeed hub discovery is not supported".into());
    }
    if path.len >= MAX_HUB_DEPTH {
        return Err("hub exceeds downstream route depth".into());
    }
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
    let node = HubNode {
        slot: controller.slot(),
        address: enumerator.address().ok_or("hub has no address")?,
        topology: controller.topology(),
        path,
        seen: 0,
    };
    if trace {
        log(&format!(
            "USB2 hub slot={} ports={} single-TT think={}",
            node.slot, hub.ports, hub.tt_think
        ));
    }
    for port in 1..=hub.ports {
        port_feature(controller, port, 3, 8)?;
    } // PORT_POWER
    controller.delay_ms(u32::from(hub.power_good) * 2 + 100);
    Ok(node)
}

fn reset_child_port<S: Seam>(
    controller: &mut Controller<S>,
    port: u8,
) -> Result<Option<u8>, String> {
    controller.delay_ms(100); // Connection debounce.
    if port_status(controller, port)? & 0x9 != 1 {
        return Ok(None);
    }
    port_feature(controller, port, 3, 4)?; // PORT_RESET
    for _ in 0..100 {
        controller.delay_ms(10);
        let status = port_status(controller, port)?;
        if status & 1 == 0 {
            return Ok(None);
        }
        if status & 0x13 == 3 && status & (1 << 20) != 0 {
            clear_changes(controller, port, status)?;
            controller.delay_ms(10); // USB reset recovery.
            return Ok(Some(if status & (1 << 9) != 0 {
                2
            } else if status & (1 << 10) != 0 {
                3
            } else {
                1
            }));
        }
    }
    Ok(None)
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
