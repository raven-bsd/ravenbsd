// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! A minimal guest xHCI controller for the QEMU `qemu-xhci` + `usb-kbd` path.
//!
//! The controller owns the operational sequence a USB core needs: reset/run, DCBAAP/CRCR/ERST,
//! the port reset, Enable Slot, Address Device, Configure Endpoint and control/interrupt
//! transfers. The MMIO/DMA seam is a trait so the host tests can run the ring/context logic
//! against a deterministic memory double; the userland driver implements it with
//! `raven-driver`'s `MmioRegion`, `DmaRegion` and `Irq`.
//!
//! The QEMU device is a standard xHCI controller (`1b36:000d`); the Pi/RP1 DWC3 offset remains
//! UNVERIFIED (R4). This model deliberately programs only the standard registers.

use crate::context::{
    MAX_INPUT_CONTEXT, SlotTopology, encode_address_input, encode_configure_input, encode_topology,
    input_context_size,
};
use crate::error::XhciError;
use crate::ring::{EventRing, ProducerRing};
use raven_rp1_xhci::Capability;
use raven_rp1_xhci::control::{ControlDirection, ControlTransfer};
use raven_rp1_xhci::regs::{
    CONFIG, CRCR, DCBAAP, ERDP, ERDP_EHB, ERSTBA, ERSTSZ, IMAN, IMAN_IE, IMAN_IP, PORT_BASE,
    PORT_STRIDE, PORTSC_CCS, PORTSC_CSC, PORTSC_PEC, PORTSC_PED, PORTSC_PP, PORTSC_PR, PORTSC_PRC,
    USBCMD_INTE, USBCMD_RESET, USBCMD_RUN, USBSTS_CNR, USBSTS_EINT, USBSTS_HCE, USBSTS_HCH,
    USBSTS_HSE,
};
use raven_rp1_xhci::trb::{Trb, TrbType};
pub mod periodic;

/// QEMU xHCI PCI vendor ID.
pub const QEMU_XHCI_VENDOR: u16 = 0x1b36;
/// QEMU xHCI PCI device ID.
pub const QEMU_XHCI_DEVICE: u16 = 0x000d;

/// DMA offset of the device-context base address array.
pub const DCBAAP_OFFSET: usize = 0x0000;
/// DMA offset of the first device's output context (not necessarily slot 1).
pub const DEVICE_CONTEXT_OFFSET: usize = 0x0800;
/// DMA offset of the input context.
pub const INPUT_CONTEXT_OFFSET: usize = 0x1000;
/// DMA offset of the command ring.
pub const COMMAND_RING_OFFSET: usize = 0x2000;
/// DMA offset of the event ring.
pub const EVENT_RING_OFFSET: usize = 0x3000;
/// DMA offset of the event ring segment table.
pub const ERST_OFFSET: usize = 0x3400;
/// DMA offset of the EP0 transfer ring.
pub const EP0_RING_OFFSET: usize = 0x4000;
/// DMA offset of the EP1 transfer ring.
pub const EP1_RING_OFFSET: usize = 0x5000;
/// DMA offset of the control-transfer buffer.
pub const CONTROL_BUFFER_OFFSET: usize = 0x6000;
/// DMA offset of the interrupt-IN buffer.
pub const INTERRUPT_BUFFER_OFFSET: usize = 0x6c00;
/// Smallest DMA buffer this layout accepts.
pub const MIN_DMA_LEN: usize = 0x8000;
/// Scratchpad pointer array starts after the fixed keyboard layout.
const SCRATCHPAD_OFFSET: usize = 0x7000;
const DMA_PAGE: usize = 4096;
pub(crate) const MAX_DEVICES: usize = 8;
// Extra devices use a private page: 2 KiB output context + 1 KiB EP0 ring.
const DEVICE_PAGE: usize = 4096;

#[derive(Clone, Copy)]
struct DeviceState {
    slot: u8,
    topology: SlotTopology,
    output: usize,
    ep0: ProducerRing,
    max_packet: u16,
}
/// TRBs in the command/event/transfer rings.
pub const RING_TRBS: u16 = 64;
/// Control endpoint DCI.
pub const EP0_DCI: u8 = 1;
/// Interrupt-IN endpoint DCI (endpoint 1 IN).
pub const EP1_DCI: u8 = 3;
/// PORTSC port-speed field shift.
const PORTSC_PS_SHIFT: u32 = 10;
/// PORTSC port-speed field mask.
const PORTSC_PS_MASK: u32 = 0xf;

/// The MMIO/DMA seam the controller drives.
pub trait Seam {
    /// Read a 32-bit MMIO register.
    fn read32(&mut self, offset: usize) -> Result<u32, XhciError>;
    /// Write a 32-bit MMIO register.
    fn write32(&mut self, offset: usize, value: u32) -> Result<(), XhciError>;
    /// Read a 64-bit MMIO register.
    fn read64(&mut self, offset: usize) -> Result<u64, XhciError> {
        let low = self.read32(offset)?;
        let high = self.read32(offset + 4)?;
        Ok(u64::from(low) | (u64::from(high) << 32))
    }
    /// Write a 64-bit MMIO register.
    fn write64(&mut self, offset: usize, value: u64) -> Result<(), XhciError> {
        // xHCI pointer registers latch low dword first, high dword second.
        self.write32(offset, value as u32)?;
        self.write32(offset + 4, (value >> 32) as u32)
    }
    /// Device-visible DMA base address.
    fn dma_bus(&self) -> u64;
    /// DMA buffer length.
    fn dma_len(&self) -> usize;
    /// Read a 32-bit DMA word.
    fn dma_read_u32(&self, offset: usize) -> Result<u32, XhciError>;
    /// Write a 32-bit DMA word.
    fn dma_write_u32(&mut self, offset: usize, value: u32) -> Result<(), XhciError>;
    /// Read a 64-bit DMA word.
    fn dma_read_u64(&self, offset: usize) -> Result<u64, XhciError>;
    /// Write a 64-bit DMA word.
    fn dma_write_u64(&mut self, offset: usize, value: u64) -> Result<(), XhciError>;
    /// Copy DMA bytes out.
    fn dma_read_bytes(&self, offset: usize, out: &mut [u8]) -> Result<(), XhciError>;
    /// Copy bytes into DMA.
    fn dma_write_bytes(&mut self, offset: usize, data: &[u8]) -> Result<(), XhciError>;
    /// Release fence before a doorbell.
    fn publish(&self) {}
    /// Acquire fence after an interrupt.
    fn acquire(&self) {}
    /// Wait between polls.
    fn delay_us(&mut self, micros: u32);
    /// Wait for the controller interrupt. The ring consumer handles acknowledgement.
    fn wait_irq(&mut self, _timeout_ns: u64) {
        self.delay_us(1000);
    }
    /// Re-arm the platform IRQ after clearing the controller's interrupt source.
    fn ack_irq(&mut self) {}
}

/// Bounded register/ring snapshot for diagnosing a failed hardware command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControllerState {
    /// USBCMD.
    pub command: u32,
    /// USBSTS.
    pub status: u32,
    /// Command ring control.
    pub crcr: u64,
    /// Device context base address array pointer.
    pub dcbaap: u64,
    /// Event ring segment table pointer.
    pub erstba: u64,
    /// Event ring dequeue pointer.
    pub erdp: u64,
    /// Next event's control/ownership word.
    pub event_control: u32,
}

/// The guest xHCI controller.
pub struct Controller<S: Seam> {
    seam: S,
    cap: Capability,
    context_size: usize,
    operational: usize,
    runtime: usize,
    doorbell: usize,
    command: ProducerRing,
    event: EventRing,
    ep0: ProducerRing,
    ep1: ProducerRing,
    slot: u8,
    port: u8,
    speed: u8,
    last_command_slot: u8,
    scratchpads: u16,
    ep0_max_packet: u16,
    devices: [Option<DeviceState>; MAX_DEVICES],
    topology: SlotTopology,
    output: usize,
    interrupt_dci: u8,
    interrupt_slot: u8,
    deferred_interrupt: Option<Trb>,
    periodic: alloc::vec::Vec<periodic::Pipe>,
    next_pipe: u64,
}

impl<S: Seam> Controller<S> {
    /// Build a controller over `seam` and decode its capability registers.
    ///
    /// # Errors
    ///
    /// Returns [`XhciError::Capability`] for unusable capability values and
    /// [`XhciError::Length`] for a DMA buffer smaller than [`MIN_DMA_LEN`].
    pub fn new(seam: S) -> Result<Self, XhciError> {
        if seam.dma_len() < MIN_DMA_LEN {
            return Err(XhciError::Length);
        }
        let mut seam = seam;
        let cap_version = seam.read32(0)?;
        let caplength = (cap_version & 0xff) as u8;
        let hci_version = (cap_version >> 16) as u16;
        let hcsparams1 = seam.read32(0x04)?;
        let hcsparams2 = seam.read32(0x08)?;
        let hccparams1 = seam.read32(0x10)?;
        let cap = Capability::decode(hci_version, hcsparams1, hccparams1);
        if caplength < 0x20 || cap.max_slots == 0 || cap.max_ports == 0 {
            return Err(XhciError::Capability);
        }
        let dboff = seam.read32(0x14)?;
        let rtsoff = seam.read32(0x18)?;
        let runtime = usize::try_from(Capability::runtime_offset(rtsoff))
            .map_err(|_| XhciError::Capability)?;
        let doorbell = usize::try_from(Capability::doorbell_offset(dboff))
            .map_err(|_| XhciError::Capability)?;
        if runtime == 0 || doorbell == 0 {
            return Err(XhciError::Capability);
        }
        let context_size = if cap.csz { 64 } else { 32 };
        let scratchpads = (((hcsparams2 >> 27) & 0x1f) | (((hcsparams2 >> 21) & 0x1f) << 5)) as u16;
        if !cap.ac64
            && seam
                .dma_bus()
                .checked_add(seam.dma_len() as u64)
                .is_none_or(|end| end > 0x1_0000_0000)
        {
            return Err(XhciError::Capability);
        }
        Ok(Self {
            seam,
            cap,
            context_size,
            operational: usize::from(caplength),
            runtime,
            doorbell,
            command: ProducerRing::new(COMMAND_RING_OFFSET, RING_TRBS)?,
            event: EventRing::new(EVENT_RING_OFFSET, RING_TRBS)?,
            ep0: ProducerRing::new(EP0_RING_OFFSET, RING_TRBS)?,
            ep1: ProducerRing::new(EP1_RING_OFFSET, RING_TRBS)?,
            slot: 0,
            port: 0,
            speed: 0,
            last_command_slot: 0,
            scratchpads,
            ep0_max_packet: 0,
            devices: [None; MAX_DEVICES],
            topology: SlotTopology::default(),
            output: DEVICE_CONTEXT_OFFSET,
            interrupt_dci: EP1_DCI,
            interrupt_slot: 0,
            deferred_interrupt: None,
            periodic: alloc::vec::Vec::new(),
            next_pipe: 0,
        })
    }

    /// Decoded capability registers.
    #[must_use]
    pub const fn capability(&self) -> Capability {
        self.cap
    }

    /// Context size in bytes.
    #[must_use]
    pub const fn context_size(&self) -> usize {
        self.context_size
    }

    /// Number of scratchpad pages required by HCSPARAMS2.
    #[must_use]
    pub const fn scratchpads(&self) -> u16 {
        self.scratchpads
    }

    /// DMA bytes required for the fixed keyboard layout and capability-declared scratchpads.
    ///
    /// Includes a page-rounded scratchpad pointer array and one 4 KiB page per scratchpad.
    /// The zero-scratchpad layout retains [`MIN_DMA_LEN`].
    #[must_use]
    pub fn required_dma_len(&self) -> usize {
        if self.scratchpads == 0 {
            MIN_DMA_LEN
        } else {
            self.scratchpad_buffers_offset() + usize::from(self.scratchpads) * DMA_PAGE
        }
    }

    fn scratchpad_buffers_offset(&self) -> usize {
        let array_pages = (usize::from(self.scratchpads) * 8).div_ceil(DMA_PAGE);
        SCRATCHPAD_OFFSET + array_pages * DMA_PAGE
    }

    /// Read the minimal hardware state after an initialization/command failure.
    ///
    /// # Errors
    /// Returns an access error if any register/ring read fails.
    pub fn state(&mut self) -> Result<ControllerState, XhciError> {
        Ok(ControllerState {
            command: self.seam.read32(self.operational)?,
            status: self.seam.read32(self.operational + 4)?,
            crcr: self.seam.read64(self.operational + usize::from(CRCR))?,
            dcbaap: self.seam.read64(self.operational + usize::from(DCBAAP))?,
            erstba: self
                .seam
                .read64(self.runtime + 0x20 + usize::from(ERSTBA))?,
            erdp: self.seam.read64(self.runtime + 0x20 + usize::from(ERDP))?,
            event_control: self
                .seam
                .dma_read_u32(EVENT_RING_OFFSET + usize::from(self.event.consumer()) * 16 + 12)?,
        })
    }

    /// Currently selected addressed slot, or zero before Address Device.
    #[must_use]
    pub const fn slot(&self) -> u8 {
        self.slot
    }

    /// Current port, or zero before a connection.
    #[must_use]
    pub const fn port(&self) -> u8 {
        self.port
    }

    /// Current port speed ID.
    #[must_use]
    pub const fn speed(&self) -> u8 {
        self.speed
    }

    /// Reset and start the controller, program the rings and power the ports.
    ///
    /// # Errors
    ///
    /// Returns [`XhciError::Length`] when DMA is smaller than [`Self::required_dma_len`],
    /// [`XhciError::Timeout`] if the controller does not leave reset/run, or a seam access error.
    pub fn init(&mut self) -> Result<(), XhciError> {
        let required = self.required_dma_len();
        if required > self.seam.dma_len() {
            return Err(XhciError::Length);
        }
        self.seam.write32(self.operational, 0)?;
        self.wait_status(USBSTS_HCH, USBSTS_HCH, 1000)?;
        self.seam.write32(self.operational, USBCMD_RESET)?;
        self.wait_register(self.operational, USBCMD_RESET, 0, 1000)?;
        self.wait_status(USBSTS_CNR, 0, 1000)?;
        // This driver supports 4 KiB scratchpad pages; reject other hardware explicitly.
        if self.seam.read32(self.operational + 8)? & 1 == 0 {
            return Err(XhciError::Capability);
        }
        let scratch_buffers = self.scratchpad_buffers_offset();
        // A hardware reset does not clear RAM or software ring indices/cycle state.
        for offset in (0..required).step_by(8) {
            self.seam.dma_write_u64(offset, 0)?;
        }
        self.command = ProducerRing::new(COMMAND_RING_OFFSET, RING_TRBS)?;
        self.event = EventRing::new(EVENT_RING_OFFSET, RING_TRBS)?;
        self.ep0 = ProducerRing::new(EP0_RING_OFFSET, RING_TRBS)?;
        self.ep1 = ProducerRing::new(EP1_RING_OFFSET, RING_TRBS)?;
        self.slot = 0;
        self.port = 0;
        self.speed = 0;
        self.last_command_slot = 0;
        self.ep0_max_packet = 0;
        self.devices = [None; MAX_DEVICES];
        self.periodic.clear();
        self.topology = SlotTopology::default();
        self.output = DEVICE_CONTEXT_OFFSET;
        self.interrupt_dci = EP1_DCI;
        self.interrupt_slot = 0;
        self.deferred_interrupt = None;
        if self.scratchpads != 0 {
            self.seam
                .dma_write_u64(DCBAAP_OFFSET, self.dma(SCRATCHPAD_OFFSET))?;
            for index in 0..usize::from(self.scratchpads) {
                self.seam.dma_write_u64(
                    SCRATCHPAD_OFFSET + index * 8,
                    self.dma(scratch_buffers + index * DMA_PAGE),
                )?;
            }
        }
        self.command.init(&mut self.seam)?;
        self.ep0.init(&mut self.seam)?;
        self.ep1.init(&mut self.seam)?;
        self.seam
            .dma_write_u64(ERST_OFFSET, self.dma(EVENT_RING_OFFSET))?;
        self.seam
            .dma_write_u32(ERST_OFFSET + 8, u32::from(RING_TRBS))?;
        self.seam.dma_write_u32(ERST_OFFSET + 12, 0)?;
        // ERSTBA can cause table DMA immediately, even before Run/Stop is set.
        self.seam.publish();

        self.seam.write32(
            self.operational + usize::from(CONFIG),
            u32::from(self.cap.max_slots),
        )?;
        self.seam.write64(
            self.operational + usize::from(DCBAAP),
            self.dma(DCBAAP_OFFSET),
        )?;
        self.seam.write64(
            self.operational + usize::from(CRCR),
            self.dma(COMMAND_RING_OFFSET) | 1,
        )?;
        self.seam.write32(self.operational + 0x14, 0)?;
        self.seam
            .write32(self.runtime + 0x20 + usize::from(ERSTSZ), 1)?;
        self.seam.write64(
            self.runtime + 0x20 + usize::from(ERDP),
            self.dma(EVENT_RING_OFFSET) | ERDP_EHB,
        )?;
        self.seam.write64(
            self.runtime + 0x20 + usize::from(ERSTBA),
            self.dma(ERST_OFFSET),
        )?;
        self.seam.write32(self.operational + 4, USBSTS_EINT)?;
        self.seam
            .write32(self.runtime + 0x20 + usize::from(IMAN), IMAN_IE | IMAN_IP)?;
        self.seam.publish();
        self.seam
            .write32(self.operational, USBCMD_RUN | USBCMD_INTE)?;
        self.wait_status(USBSTS_HCH, 0, 200)?;

        for port in 1..=self.cap.max_ports {
            let offset = self.port_offset(port);
            let status = self.seam.read32(offset)?;
            self.seam
                .write32(offset, neutral_portsc(status) | PORTSC_PP)?;
        }
        Ok(())
    }

    /// Poll for a connected port for up to `timeout_ms`.
    ///
    /// # Errors
    ///
    /// Returns [`XhciError::NoPort`] when no port is connected.
    pub fn wait_for_port(&mut self, timeout_ms: u32) -> Result<u8, XhciError> {
        for _ in 0..timeout_ms {
            for port in 1..=self.cap.max_ports {
                let status = self.seam.read32(self.port_offset(port))?;
                if status & PORTSC_CCS != 0 {
                    self.port = port;
                    self.speed = ((status >> PORTSC_PS_SHIFT) & PORTSC_PS_MASK) as u8;
                    return Ok(port);
                }
            }
            self.seam.delay_us(1000);
        }
        Err(XhciError::NoPort)
    }

    /// Whether `port` currently reports a connected device (`PORTSC.CCS`).
    ///
    /// A host-polled driver uses this to notice an unplug during a keyboard session without
    /// waiting for an interrupt endpoint completion.
    ///
    /// # Errors
    ///
    /// Returns an access error from the controller register read.
    pub fn port_connected(&mut self, port: u8) -> Result<bool, XhciError> {
        let status = self.seam.read32(self.port_offset(port))?;
        Ok(status & PORTSC_CCS != 0)
    }

    /// Reset the connected port and return its speed ID.
    ///
    /// # Errors
    ///
    /// Returns [`XhciError::NoPort`] when the port is disconnected or [`XhciError::Timeout`] if
    /// the reset does not complete.
    pub fn reset_port(&mut self, port: u8) -> Result<u8, XhciError> {
        let offset = self.port_offset(port);
        let status = self.seam.read32(offset)?;
        if status & PORTSC_CCS == 0 {
            return Err(XhciError::NoPort);
        }
        let value = neutral_portsc(status) | PORTSC_PP | PORTSC_PR;
        self.seam.write32(offset, value)?;
        for _ in 0..2000 {
            let status = self.seam.read32(offset)?;
            if status & PORTSC_CCS == 0 {
                return Err(XhciError::NoPort);
            }
            if status & PORTSC_PR == 0 && status & PORTSC_PED != 0 {
                let clear =
                    neutral_portsc(status) | (status & (PORTSC_PRC | PORTSC_PEC | PORTSC_CSC));
                self.seam.write32(offset, clear)?;
                self.port = port;
                self.speed = ((status >> PORTSC_PS_SHIFT) & PORTSC_PS_MASK) as u8;
                return Ok(self.speed);
            }
            self.seam.delay_us(1000);
        }
        Err(XhciError::Timeout)
    }

    /// Enable Slot and return the assigned slot.
    ///
    /// # Errors
    ///
    /// Returns [`XhciError::Slot`] for slot zero or a controller error.
    pub fn enable_slot(&mut self) -> Result<u8, XhciError> {
        self.command(Trb::enable_slot())?;
        let slot = self.last_command_slot();
        if slot == 0 {
            return Err(XhciError::Slot(slot));
        }
        Ok(slot)
    }

    /// Prove command-ring and event-ring DMA before USB enumeration.
    ///
    /// # Errors
    /// Returns a controller completion error or timeout.
    pub fn no_op(&mut self) -> Result<(), XhciError> {
        self.command(Trb {
            parameter: 0,
            status: 0,
            control: 23 << 10,
        })
    }

    /// Address the device on `slot`.
    ///
    /// # Errors
    ///
    /// Returns an [`XhciError`] for an invalid slot or a command failure.
    pub fn address_device(
        &mut self,
        slot: u8,
        port: u8,
        speed: u8,
        max_packet: u16,
    ) -> Result<(), XhciError> {
        self.address_routed_device(
            slot,
            SlotTopology {
                root_port: port,
                speed,
                ..SlotTopology::default()
            },
            max_packet,
        )
    }

    /// Address a root device or a routed USB 2 child with private output context and EP0 ring.
    ///
    /// # Errors
    /// Returns Length when the bounded device/DMA capacity is exhausted.
    pub fn address_routed_device(
        &mut self,
        slot: u8,
        topology: SlotTopology,
        max_packet: u16,
    ) -> Result<(), XhciError> {
        if slot == 0 || slot > self.cap.max_slots {
            return Err(XhciError::Slot(slot));
        }
        if self
            .devices
            .iter()
            .flatten()
            .any(|device| device.slot == slot)
        {
            return Err(XhciError::Slot(slot));
        }
        let bank = self
            .devices
            .iter()
            .position(Option::is_none)
            .ok_or(XhciError::Length)?;
        let (output, ring) = if bank == 0 {
            (DEVICE_CONTEXT_OFFSET, EP0_RING_OFFSET)
        } else {
            let base = self.required_dma_len() + (bank - 1) * DEVICE_PAGE;
            if base + DEVICE_PAGE > self.periodic_floor() {
                return Err(XhciError::Length);
            }
            (base, base + 0x800)
        };
        let ep0 = ProducerRing::new(ring, RING_TRBS)?;
        for offset in (output..output + 32 * self.context_size).step_by(8) {
            self.seam.dma_write_u64(offset, 0)?;
        }
        for offset in (ring..ring + usize::from(RING_TRBS) * 16).step_by(8) {
            self.seam.dma_write_u64(offset, 0)?;
        }
        ep0.init(&mut self.seam)?;
        self.seam
            .dma_write_u64(DCBAAP_OFFSET + usize::from(slot) * 8, self.dma(output))?;
        let mut context = [0u8; MAX_INPUT_CONTEXT];
        let size = input_context_size(self.context_size);
        encode_address_input(
            self.context_size,
            topology.root_port,
            topology.speed,
            self.dma(ring),
            max_packet,
            &mut context[..size],
        )?;
        encode_topology(self.context_size, topology, &mut context[..size])?;
        self.seam
            .dma_write_bytes(INPUT_CONTEXT_OFFSET, &context[..size])?;
        let input = self.dma(INPUT_CONTEXT_OFFSET);
        let trb = Trb::address_device(slot, input).ok_or(XhciError::Slot(slot))?;
        self.command(trb)?;
        self.save_device();
        self.devices[bank] = Some(DeviceState {
            slot,
            topology,
            output,
            ep0,
            max_packet,
        });
        self.slot = slot;
        self.port = topology.root_port;
        self.speed = topology.speed;
        self.ep0_max_packet = max_packet;
        self.output = output;
        self.ep0 = ep0;
        self.topology = topology;
        Ok(())
    }

    fn save_device(&mut self) {
        if let Some(device) = self
            .devices
            .iter_mut()
            .flatten()
            .find(|d| d.slot == self.slot)
        {
            device.ep0 = self.ep0;
            device.max_packet = self.ep0_max_packet;
            device.topology = self.topology;
        }
    }

    /// Switch the serialized control pipe to an already addressed device.
    ///
    /// # Errors
    /// Returns Slot for an unknown slot.
    pub fn select_device(&mut self, slot: u8) -> Result<(), XhciError> {
        self.save_device();
        let device = self
            .devices
            .iter()
            .flatten()
            .find(|d| d.slot == slot)
            .copied()
            .ok_or(XhciError::Slot(slot))?;
        self.slot = slot;
        self.topology = device.topology;
        self.port = device.topology.root_port;
        self.speed = device.topology.speed;
        self.ep0 = device.ep0;
        self.output = device.output;
        self.ep0_max_packet = device.max_packet;
        Ok(())
    }

    /// Disable a slot before reusing its private DMA bank.
    ///
    /// # Errors
    /// Returns a controller error if Disable Slot fails.
    pub fn disable_slot(&mut self, slot: u8) -> Result<(), XhciError> {
        if slot == 0 || slot > self.cap.max_slots {
            return Err(XhciError::Slot(slot));
        }
        self.command(Trb {
            parameter: 0,
            status: 0,
            control: (10 << 10) | (u32::from(slot) << 24),
        })?;
        self.seam.dma_write_u64(usize::from(slot) * 8, 0)?;
        // Disable Slot completion is the fence for every endpoint in this slot.
        self.periodic.retain(|p| p.slot != slot);
        if let Some(device) = self
            .devices
            .iter_mut()
            .find(|d| d.is_some_and(|d| d.slot == slot))
        {
            *device = None;
        }
        if self.slot == slot {
            self.slot = 0;
        }
        if self.interrupt_slot == slot {
            self.interrupt_slot = 0;
            self.deferred_interrupt = None;
            // A new keyboard starts at TRB zero with DCS=1. Clear stale
            // cycle bits only after Disable Slot fenced the previous owner.
            for offset in
                (EP1_RING_OFFSET..EP1_RING_OFFSET + usize::from(RING_TRBS) * 16).step_by(8)
            {
                self.seam.dma_write_u64(offset, 0)?;
            }
            self.ep1 = ProducerRing::new(EP1_RING_OFFSET, RING_TRBS)?;
            self.ep1.init(&mut self.seam)?;
        }
        Ok(())
    }

    /// Mark the current high-speed USB 2 hub and its TT before addressing children.
    ///
    /// # Errors
    /// Returns Unsupported for SuperSpeed hubs or invalid port counts.
    pub fn configure_hub(&mut self, ports: u8, tt_think: u8) -> Result<(), XhciError> {
        if self.speed > 3 || ports == 0 || ports > 15 || tt_think > 3 {
            return Err(XhciError::Unsupported);
        }
        let topology = SlotTopology {
            hub_ports: ports,
            tt_think,
            multi_tt: self.speed != 3 && self.topology.multi_tt,
            ..self.topology
        }; // Alternate zero: single TT.
        let mut context = [0; MAX_INPUT_CONTEXT];
        context[4..8].copy_from_slice(&1u32.to_le_bytes());
        self.seam.dma_read_bytes(
            self.output,
            &mut context[self.context_size..2 * self.context_size],
        )?;
        encode_topology(self.context_size, topology, &mut context)?;
        self.seam.dma_write_bytes(
            INPUT_CONTEXT_OFFSET,
            &context[..input_context_size(self.context_size)],
        )?;
        self.command(Trb {
            parameter: self.dma(INPUT_CONTEXT_OFFSET),
            status: 0,
            control: (12 << 10) | (u32::from(self.slot) << 24),
        })?;
        self.topology = topology;
        self.save_device();
        Ok(())
    }

    /// Location of the selected device.
    #[must_use]
    pub const fn topology(&self) -> SlotTopology {
        self.topology
    }

    /// Bounded delay for USB power/debounce/reset recovery.
    pub fn delay_ms(&mut self, millis: u32) {
        self.seam.delay_us(millis.saturating_mul(1000));
    }

    fn update_ep0_packet_size(&mut self, max_packet: u16) -> Result<(), XhciError> {
        if max_packet == self.ep0_max_packet {
            return Ok(());
        }
        if !matches!(max_packet, 8 | 16 | 32 | 64 | 512) {
            return Err(XhciError::Capability);
        }
        // Evaluate Context takes an EP0-only input context copied from the device's output
        // context; do not reset its live transfer-ring dequeue or endpoint state.
        let mut context = [0; MAX_INPUT_CONTEXT];
        let endpoint = 2 * self.context_size;
        self.seam.dma_read_bytes(
            self.output + self.context_size,
            &mut context[endpoint..endpoint + self.context_size],
        )?;
        context[4..8].copy_from_slice(&2u32.to_le_bytes());
        let word = &mut context[endpoint + 4..endpoint + 8];
        let old = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        word.copy_from_slice(&((old & 0xffff) | (u32::from(max_packet) << 16)).to_le_bytes());
        self.seam.dma_write_bytes(
            INPUT_CONTEXT_OFFSET,
            &context[..input_context_size(self.context_size)],
        )?;
        self.command(Trb {
            parameter: self.dma(INPUT_CONTEXT_OFFSET),
            status: 0,
            control: (13 << 10) | (u32::from(self.slot) << 24),
        })?;
        self.ep0_max_packet = max_packet;
        Ok(())
    }

    /// Configure the interrupt-IN endpoint (DCI 3) on `slot`.
    ///
    /// # Errors
    ///
    /// Returns an [`XhciError`] for an invalid slot or a command failure.
    pub fn configure_interrupt(
        &mut self,
        slot: u8,
        port: u8,
        speed: u8,
        max_packet: u16,
        interval: u8,
    ) -> Result<(), XhciError> {
        if slot != self.slot || port != self.port || speed != self.speed {
            return Err(XhciError::Slot(slot));
        }
        self.configure_interrupt_endpoint(0x81, max_packet, interval)
    }

    /// Configure the descriptor-selected interrupt IN endpoint for the current device.
    ///
    /// # Errors
    /// Returns Unsupported for invalid endpoint addresses or packet sizes.
    pub fn configure_interrupt_endpoint(
        &mut self,
        endpoint: u8,
        max_packet: u16,
        interval: u8,
    ) -> Result<(), XhciError> {
        if endpoint & 0xf0 != 0x80 || endpoint & 15 == 0 || !(8..=1024).contains(&max_packet) {
            return Err(XhciError::Unsupported);
        }
        let dci = (endpoint & 15) * 2 + 1;
        let mut context = [0u8; MAX_INPUT_CONTEXT];
        let size = input_context_size(self.context_size);
        encode_configure_input(
            self.context_size,
            self.port,
            self.speed,
            self.dma(self.ep0.offset()),
            self.dma(EP1_RING_OFFSET),
            max_packet,
            interval,
            &mut context[..size],
        )?;
        let stride = self.context_size;
        context.copy_within(4 * stride..5 * stride, (usize::from(dci) + 1) * stride);
        if dci != EP1_DCI {
            context[4 * stride..5 * stride].fill(0);
        }
        // Add only slot + selected endpoint. Do not reset a live EP0 context.
        context[4..8].copy_from_slice(&(1u32 | (1u32 << dci)).to_le_bytes());
        let last = self.last_endpoint(self.slot).max(dci);
        context[stride..stride + 4].copy_from_slice(&(u32::from(last) << 27).to_le_bytes());
        encode_topology(stride, self.topology, &mut context[..size])?;
        self.seam
            .dma_write_bytes(INPUT_CONTEXT_OFFSET, &context[..size])?;
        let input = self.dma(INPUT_CONTEXT_OFFSET);
        let trb = Trb::configure_endpoint(self.slot, input).ok_or(XhciError::Slot(self.slot))?;
        self.command(trb)?;
        self.interrupt_dci = dci;
        self.interrupt_slot = self.slot;
        Ok(())
    }

    /// Run one control transfer (EP0).
    ///
    /// # Errors
    ///
    /// Returns [`XhciError::Length`] for a length mismatch, a controller timeout or a non-success
    /// completion code.
    pub fn control(
        &mut self,
        setup: [u8; 8],
        data: &mut [u8],
        direction: ControlDirection,
    ) -> Result<usize, XhciError> {
        let length = u16::try_from(data.len()).map_err(|_| XhciError::Length)?;
        if data.len() > SCRATCHPAD_OFFSET - CONTROL_BUFFER_OFFSET
            || (self.interrupt_slot != 0
                && data.len() > INTERRUPT_BUFFER_OFFSET - CONTROL_BUFFER_OFFSET)
        {
            return Err(XhciError::Length);
        }
        if direction == ControlDirection::NoData && length != 0 {
            return Err(XhciError::Length);
        }
        let address = self.dma(CONTROL_BUFFER_OFFSET);
        if direction == ControlDirection::Out {
            self.seam.dma_write_bytes(CONTROL_BUFFER_OFFSET, data)?;
        } else if direction == ControlDirection::In {
            let zeros = [0u8; 1024];
            let take = data.len().min(zeros.len());
            self.seam
                .dma_write_bytes(CONTROL_BUFFER_OFFSET, &zeros[..take])?;
        }
        let transfer =
            ControlTransfer::new(setup, address, length, direction).ok_or(XhciError::Length)?;
        let (trbs, count) = transfer.trbs();
        // Slot/endpoint selection belongs to the doorbell, NOT to transfer TRB control bits
        // (which instead contain Setup TRT / Data and Status DIR). Publish the Setup cycle
        // only after all following stages are ready, even if the HC is already fetching.
        let (first, control) = self.ep0.push_deferred(&mut self.seam, trbs[0])?;
        for trb in trbs.iter().take(usize::from(count)).skip(1) {
            self.ep0.push(&mut self.seam, *trb)?;
        }
        self.seam.publish();
        self.seam
            .dma_write_u32(self.ep0.offset() + usize::from(first) * 16 + 12, control)?;
        self.ring_doorbell(self.slot, u32::from(EP0_DCI))?;
        let event = self.wait_transfer(EP0_DCI)?;
        let code = event.completion_code();
        if code == 6 {
            // A stalled optional control request halts EP0. Skip any
            // unexecuted stages of this TD before the next request.
            let target = (u32::from(self.slot) << 24) | (u32::from(EP0_DCI) << 16);
            self.command(Trb {
                parameter: 0,
                status: 0,
                control: target | (14 << 10),
            })?;
            let next = self.dma(self.ep0.offset() + usize::from(self.ep0.enqueue()) * 16);
            self.command(Trb {
                parameter: next | u64::from(self.ep0.cycle()),
                status: 0,
                control: target | (16 << 10),
            })?;
        }
        if code != 1 && code != 13 {
            return Err(XhciError::Completion(code));
        }
        if direction == ControlDirection::In {
            self.seam.dma_read_bytes(CONTROL_BUFFER_OFFSET, data)?;
        }
        let transferred = usize::from(length).saturating_sub((event.status & 0xff_ffff) as usize);
        // The first eight bytes of a device descriptor establish the full-speed EP0 MPS.
        if direction == ControlDirection::In
            && setup[0] == 0x80
            && setup[1] == 6
            && setup[3] == 1
            && transferred >= 8
        {
            let max_packet = if self.speed >= 4 {
                1u16.checked_shl(u32::from(data[7]))
                    .ok_or(XhciError::Capability)?
            } else {
                u16::from(data[7])
            };
            self.update_ep0_packet_size(max_packet)?;
        }
        Ok(transferred)
    }

    /// Run a no-data control transfer.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::control`].
    pub fn control_no_data(&mut self, setup: [u8; 8]) -> Result<(), XhciError> {
        self.control(setup, &mut [], ControlDirection::NoData)?;
        Ok(())
    }

    /// Queue one interrupt-IN transfer on EP1.
    ///
    /// # Errors
    ///
    /// Returns an [`XhciError`] when the ring cannot accept the TRB.
    pub fn interrupt_in(&mut self, length: u8) -> Result<(), XhciError> {
        let trb = Trb::normal(self.dma(INTERRUPT_BUFFER_OFFSET), u16::from(length), true);
        self.ep1.push(&mut self.seam, trb)?;
        self.ring_doorbell(self.slot, u32::from(self.interrupt_dci))
    }

    /// Poll one event from the event ring.
    ///
    /// # Errors
    ///
    /// Returns an [`XhciError`] when the DMA access fails.
    pub fn poll_event(&mut self) -> Result<Option<Trb>, XhciError> {
        if let Some(event) = self.deferred_interrupt.take() {
            return Ok(Some(event));
        }
        while let Some(event) = self.poll_hardware_event()? {
            if !self.route_periodic(event)? {
                return Ok(Some(event));
            }
        }
        Ok(None)
    }

    fn poll_hardware_event(&mut self) -> Result<Option<Trb>, XhciError> {
        let event = self.event.pop(&self.seam)?;
        if let Some(event) = event {
            let address = self.event.dequeue_address(self.seam.dma_bus());
            self.seam
                .write64(self.runtime + 0x20 + usize::from(ERDP), address | ERDP_EHB)?;
            self.seam.write32(self.operational + 4, USBSTS_EINT)?;
            self.seam
                .write32(self.runtime + 0x20 + usize::from(IMAN), IMAN_IE | IMAN_IP)?;
            // Ensure posted controller acknowledgment reaches the device before GIC re-arm.
            let _ = self.seam.read32(self.runtime + 0x20 + usize::from(IMAN))?;
            self.seam.ack_irq();
            return Ok(Some(event));
        }
        Ok(None)
    }

    /// Read the interrupt-IN buffer after a completed transfer.
    ///
    /// # Errors
    ///
    /// Returns an [`XhciError`] when the DMA access fails.
    pub fn read_interrupt(&self, out: &mut [u8]) -> Result<(), XhciError> {
        self.seam.dma_read_bytes(INTERRUPT_BUFFER_OFFSET, out)
    }

    /// Wait for the next EP1 interrupt-IN transfer event.
    ///
    /// This is the bounded wait the HID adapter uses after an interrupt-IN transfer
    /// has been primed. It acknowledges the controller interrupt and advances the
    /// event-ring dequeue pointer, exactly like the control-transfer wait path.
    ///
    /// # Errors
    ///
    /// Returns [`XhciError::Timeout`] when no EP1 transfer event arrives within the
    /// bounded wait, or the DMA error from the event ring.
    pub fn wait_interrupt(&mut self) -> Result<Trb, XhciError> {
        self.wait_transfer(self.interrupt_dci)
    }

    /// Wait for a transfer event for `endpoint`.
    fn wait_transfer(&mut self, endpoint: u8) -> Result<Trb, XhciError> {
        if endpoint == self.interrupt_dci
            && self.slot == self.interrupt_slot
            && let Some(event) = self.deferred_interrupt.take()
        {
            return Ok(event);
        }
        let slot = self.slot;
        self.wait_event(|event| {
            event.kind() == TrbType::TransferEvent
                && event.endpoint() == endpoint
                && event.slot() == slot
        })
    }

    fn command(&mut self, trb: Trb) -> Result<(), XhciError> {
        let index = self.command.push(&mut self.seam, trb)?;
        let address = self.dma(COMMAND_RING_OFFSET + usize::from(index) * 16);
        self.seam.publish();
        self.ring_doorbell(0, 0)?;
        let event = self.wait_event(|event| {
            event.kind() == TrbType::CommandCompletion && event.parameter & !0xf == address
        })?;
        self.last_command_slot = event.slot();
        let code = event.completion_code();
        if code != 1 {
            return Err(XhciError::Completion(code));
        }
        Ok(())
    }

    fn wait_event(&mut self, matches: impl Fn(Trb) -> bool) -> Result<Trb, XhciError> {
        for _ in 0..2000 {
            if let Some(event) = self.drain_until(&matches)? {
                return Ok(event);
            }
            self.seam.wait_irq(1_000_000);
            // A completion may be visible even on timeout. Back off only
            // if the wait returned without the requested event.
            if let Some(event) = self.drain_until(&matches)? {
                return Ok(event);
            }
            self.seam.delay_us(500);
        }
        Err(XhciError::Timeout)
    }

    // One IRQ can cover several completions. Recheck after each ack,
    // bounded to one ring so a busy producer cannot defeat the timeout.
    fn drain_until(&mut self, matches: &impl Fn(Trb) -> bool) -> Result<Option<Trb>, XhciError> {
        for _ in 0..RING_TRBS {
            let Some(event) = self.poll_hardware_event()? else {
                break;
            };
            if matches(event) {
                return Ok(Some(event));
            }
            self.defer_interrupt(event)?;
        }
        Ok(None)
    }

    fn last_command_slot(&self) -> u8 {
        self.last_command_slot
    }

    fn defer_interrupt(&mut self, event: Trb) -> Result<(), XhciError> {
        if self.route_periodic(event)? {
            return Ok(());
        }
        if event.kind() == TrbType::TransferEvent
            && event.slot() == self.interrupt_slot
            && event.endpoint() == self.interrupt_dci
        {
            if self.deferred_interrupt.is_some() {
                return Err(XhciError::Length);
            }
            // The boot-keyboard path permits exactly one outstanding interrupt transfer.
            self.deferred_interrupt = Some(event);
        }
        Ok(())
    }

    /// Selected interrupt endpoint's xHCI DCI.
    #[must_use]
    pub const fn interrupt_dci(&self) -> u8 {
        self.interrupt_dci
    }

    fn ring_doorbell(&mut self, slot: u8, target: u32) -> Result<(), XhciError> {
        let offset = self
            .doorbell
            .checked_add(usize::from(slot).saturating_mul(4))
            .ok_or(XhciError::Length)?;
        self.seam.publish();
        self.seam.write32(offset, target)?;
        // Flush the posted PCIe write before waiting.
        let _ = self.seam.read32(offset)?;
        Ok(())
    }

    fn port_offset(&self, port: u8) -> usize {
        self.operational
            + usize::from(PORT_BASE)
            + usize::from(port.saturating_sub(1)) * usize::from(PORT_STRIDE)
    }

    fn dma(&self, offset: usize) -> u64 {
        self.seam.dma_bus().saturating_add(offset as u64)
    }

    fn wait_status(&mut self, mask: u32, expected: u32, attempts: u32) -> Result<(), XhciError> {
        self.wait_register(self.operational + 4, mask, expected, attempts)
    }

    fn wait_register(
        &mut self,
        offset: usize,
        mask: u32,
        expected: u32,
        attempts: u32,
    ) -> Result<(), XhciError> {
        for _ in 0..attempts {
            let status = self.seam.read32(offset)?;
            if status & mask == expected {
                return Ok(());
            }
            if offset == self.operational + 4 && status & (USBSTS_HCE | USBSTS_HSE) != 0 {
                return Err(XhciError::Capability);
            }
            self.seam.delay_us(1000);
        }
        Err(XhciError::Timeout)
    }
}

// Preserve RO status and ordinary RWS state only. PED is RW1C (one disables the port),
// PR/WPR are action bits, and change bits must be acknowledged explicitly.
fn neutral_portsc(status: u32) -> u32 {
    const RO: u32 = (1 << 0) | (1 << 3) | (0xf << 10) | (1 << 30);
    const RWS: u32 = (0xf << 5) | (1 << 9) | (3 << 14) | (7 << 25);
    status & (RO | RWS)
}

#[cfg(test)]
#[path = "controller_ut.rs"]
mod tests;
