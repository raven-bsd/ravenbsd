// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Assertions for the xHCI capability/port controller.

use super::*;
use core::cell::Cell;

#[test]
fn periodic_duplex_uses_disjoint_banks_and_short_input_lengths() {
    use raven_usb_core::{Configuration, claims::Claims};
    let mut c = Controller::new(FakeSeam::new()).unwrap();
    c.init().unwrap();
    let slot = c.enable_slot().unwrap();
    c.address_device(slot, 1, 3, 64).unwrap();
    let mut claims = Claims::default();
    let bytes = include_bytes!("../../raven-usb-audio/tests/data/m0.usb");
    assert!(claims.attach(slot, Configuration::parse(&bytes[18..]).unwrap()));
    let play = claims.claim(slot, 1).unwrap();
    let mic = claims.claim(slot, 2).unwrap();
    assert!(c.open_iso(&claims, &mic, 1, 2).is_err());
    let a = c.open_iso(&claims, &play, 1, 2).unwrap();
    let out = c.periodic_floor();
    let b = c.open_iso(&claims, &mic, 1, 0x82).unwrap();
    let input = c.periodic_floor();
    let hid = claims.claim(slot, 3).unwrap();
    assert!(c.open_iso(&claims, &hid, 0, 0x81).is_err());
    let buttons = c.open_interrupt_in(&claims, &hid, 0, 0x81).unwrap();
    let interrupt = c.periodic_floor();
    assert!(interrupt < input);
    c.submit_iso(&buttons, None).unwrap();
    let normal = crate::read_trb(&c.seam, interrupt).unwrap();
    assert_eq!((normal.control >> 10) & 63, 1);
    assert_eq!(normal.control >> 31, 0);
    c.seam.dma_write_bytes(interrupt + 1024, &[1, 2]).unwrap();
    let mut button = Trb::transfer_event(slot, 3, 13, c.dma(interrupt)).unwrap();
    button.status |= normal.status - 2;
    c.seam.complete(button);
    c.no_op().unwrap();
    let mut report = [0; 64];
    assert_eq!(
        c.reap_iso(&buttons, &mut report).unwrap().unwrap().actual,
        2
    );
    assert_eq!(&report[..2], &[1, 2]);
    c.close_iso(buttons).unwrap();
    assert!(input + 4096 <= out);
    assert_eq!(periodic::interval(3, 4), Ok(8));
    assert_eq!(periodic::interval(1, 1), Ok(8));
    assert_eq!(periodic::interval(1, 4), Ok(64));
    assert!(periodic::interval(2, 1).is_err());
    assert!(c.submit_iso(&a, Some(&[1; 193])).is_err());
    for _ in 0..32 {
        c.submit_iso(&a, Some(&[5; 192])).unwrap();
    }
    assert_eq!(c.submit_iso(&a, Some(&[5; 192])), Err(XhciError::RingFull));
    c.submit_iso(&b, None).unwrap();
    assert_eq!(
        (crate::read_trb(&c.seam, out).unwrap().control >> 10) & 63,
        5
    );
    c.seam.dma_write_bytes(input + 1024, &[7; 60]).unwrap();
    let mut short = Trb::transfer_event(slot, 5, 13, c.dma(input)).unwrap();
    short.status |= 4;
    c.seam.complete(short);
    c.seam
        .complete(Trb::transfer_event(slot, 4, 1, c.dma(out)).unwrap());
    c.no_op().unwrap();
    let mut bytes = [0; 64];
    assert_eq!(c.reap_iso(&b, &mut bytes).unwrap().unwrap().actual, 60);
    assert_eq!(bytes[59..], [7, 0, 0, 0, 0]);
    assert_eq!(c.reap_iso(&a, &mut []).unwrap().unwrap().actual, 192);
    c.submit_iso(&a, Some(&[6; 192])).unwrap();
    assert!(!crate::read_trb(&c.seam, out).unwrap().cycle());
    // Completion queued immediately before cancellation must not migrate
    // into the new generation when the DMA bank is reused.
    c.submit_iso(&b, None).unwrap();
    c.seam
        .complete(Trb::transfer_event(slot, 5, 1, c.dma(input + 16)).unwrap());
    c.close_iso(b).unwrap();
    assert_eq!(c.periodic_floor(), out);
    let b = c.open_iso(&claims, &mic, 1, 0x82).unwrap();
    c.submit_iso(&b, None).unwrap();
    assert_eq!(c.reap_iso(&b, &mut bytes).unwrap(), None);
    c.disable_slot(slot).unwrap();
    assert_eq!(c.periodic_floor(), c.seam.dma_len());
    assert!(c.submit_iso(&a, Some(&[6; 192])).is_err());
}

struct FakeSeam {
    regs: std::boxed::Box<[u32]>,
    dma: std::boxed::Box<[u8]>,
    bus: u64,
    reset_reads: u8,
    commands: usize,
    events: usize,
    transfers: usize,
    published: Cell<bool>,
    writes: std::vec::Vec<(usize, u32)>,
    next_slot: u8,
    transfer_indices: [usize; 32],
    elapsed_ns: u64,
    acks: usize,
    on_ack: Option<Trb>,
    on_irq: Option<Trb>,
    missed_irq: Option<Trb>,
}

impl FakeSeam {
    fn new() -> Self {
        let mut seam = Self {
            regs: std::vec![0; 0x4000].into_boxed_slice(),
            dma: std::vec![0; 0x1_0000].into_boxed_slice(),
            bus: 0x4_0610_8000,
            reset_reads: 0,
            commands: 0,
            events: 0,
            transfers: 0,
            published: Cell::new(false),
            writes: std::vec::Vec::new(),
            next_slot: 7,
            transfer_indices: [0; 32],
            elapsed_ns: 0,
            acks: 0,
            on_ack: None,
            on_irq: None,
            missed_irq: None,
        };
        seam.regs[0] = 0x40 | (0x0110 << 16);
        seam.regs[1] = 32 | (2 << 24);
        seam.regs[4] = 1 | (1 << 2);
        seam.regs[5] = 0x2000;
        seam.regs[6] = 0x3000;
        seam.regs[(0x40 + 4) / 4] = USBSTS_HCH;
        seam.regs[(0x40 + 8) / 4] = 1;
        seam
    }

    fn set_port(&mut self, port: u8, value: u32) {
        let offset = 0x40 + 0x400 + usize::from(port.saturating_sub(1)) * 0x10;
        self.regs[offset / 4] = value;
    }

    fn complete(&mut self, event: Trb) {
        let size = usize::from(RING_TRBS);
        let offset = EVENT_RING_OFFSET + self.events % size * 16;
        let cycle = (self.events / size).is_multiple_of(2);
        crate::ring::write_trb(self, offset, event.with_cycle(cycle)).unwrap();
        self.events += 1;
    }
}

impl Seam for FakeSeam {
    fn read32(&mut self, offset: usize) -> Result<u32, XhciError> {
        if offset == 0x40 && self.reset_reads != 0 {
            self.reset_reads -= 1;
            if self.reset_reads == 0 {
                self.regs[0x40 / 4] = 0;
                self.regs[0x44 / 4] = USBSTS_HCH;
            }
        }
        self.regs.get(offset / 4).copied().ok_or(XhciError::Access)
    }
    fn write32(&mut self, offset: usize, value: u32) -> Result<(), XhciError> {
        self.writes.push((offset, value));
        if offset == 0x40 {
            assert_eq!(self.reset_reads, 0, "write before reset completed");
            if value & USBCMD_RESET != 0 {
                assert_ne!(self.regs[0x44 / 4] & USBSTS_HCH, 0, "reset while running");
                self.reset_reads = 3;
                self.regs[0x44 / 4] = USBSTS_HCH | USBSTS_CNR;
                self.commands = 0;
                self.events = 0;
                self.transfers = 0;
                self.next_slot = 7;
                self.transfer_indices = [0; 32];
            } else {
                self.regs[0x44 / 4] = if value & USBCMD_RUN == 0 {
                    USBSTS_HCH
                } else {
                    0
                };
            }
        } else if offset == 0x44 {
            self.regs[offset / 4] &= !(value & USBSTS_EINT);
            return Ok(());
        } else if offset == 0x3030 {
            assert!(self.published.get(), "ERSTBA before publishing DMA");
            assert_eq!(
                self.dma_read_u64(ERST_OFFSET)?,
                self.bus + EVENT_RING_OFFSET as u64
            );
        } else if offset == 0x2000 {
            assert!(self.published.get(), "doorbell before publishing DMA");
            let trb = crate::ring::read_trb(self, COMMAND_RING_OFFSET + self.commands * 16)?;
            let kind = (trb.control >> 10) & 0x3f;
            let slot = if kind == 9 {
                let slot = self.next_slot;
                self.next_slot += 1;
                slot
            } else if kind == 23 {
                0
            } else {
                trb.slot()
            };
            if kind == 11 {
                let output = (self.dma_read_u64(usize::from(slot) * 8)? - self.bus) as usize;
                assert!(output + 32 * 64 <= self.dma.len());
                let input = INPUT_CONTEXT_OFFSET + if self.regs[4] & 4 != 0 { 64 } else { 32 };
                let stride = if self.regs[4] & 4 != 0 { 64 } else { 32 };
                // Model the HC copying input slot + EP0 to its independent output context.
                let context = self.dma[input..input + 2 * stride].to_vec();
                self.dma[output..output + 2 * stride].copy_from_slice(&context);
            }
            crate::ring::write_trb(
                self,
                EVENT_RING_OFFSET + self.events * 16,
                Trb {
                    parameter: self.bus + COMMAND_RING_OFFSET as u64 + self.commands as u64 * 16,
                    status: 1 << 24,
                    control: (33 << 10) | (u32::from(slot) << 24) | 1,
                },
            )?;
            self.commands += 1;
            self.events += 1;
        } else if (0x2004..0x2080).contains(&offset) && value == u32::from(EP0_DCI) {
            assert!(self.published.get());
            let slot = (offset - 0x2000) / 4;
            let output = (self.dma_read_u64(slot * 8)? - self.bus) as usize;
            let stride = if self.regs[4] & 4 != 0 { 64 } else { 32 };
            let ring = (self.dma_read_u64(output + stride + 8)? & !15) - self.bus;
            let first = ring as usize + self.transfer_indices[slot] * 16;
            let setup = crate::ring::read_trb(self, first)?;
            let setup_bytes = setup.parameter.to_le_bytes();
            let length = usize::from(u16::from_le_bytes([setup_bytes[6], setup_bytes[7]]));
            let input = setup_bytes[0] & 0x80 != 0;
            let trt = if length == 0 {
                0
            } else if input {
                3
            } else {
                2
            };
            assert_eq!(
                setup.control >> 16,
                trt,
                "Setup TRT, no endpoint/slot stamp"
            );
            let count = if length == 0 { 2 } else { 3 };
            if length != 0 {
                let data = crate::ring::read_trb(self, first + 16)?;
                assert_eq!(data.control >> 16, u32::from(input), "Data DIR");
            }
            let status = crate::ring::read_trb(self, first + (count - 1) * 16)?;
            assert_eq!(
                status.control >> 16,
                u32::from(length == 0 || !input),
                "Status DIR"
            );
            self.transfers += count;
            self.transfer_indices[slot] += count;
            crate::ring::write_trb(
                self,
                EVENT_RING_OFFSET + self.events * 16,
                Trb {
                    parameter: self.bus + first as u64 + (count - 1) as u64 * 16,
                    status: 1 << 24,
                    control: (32 << 10) | (u32::from(EP0_DCI) << 16) | ((slot as u32) << 24) | 1,
                },
            )?;
            self.events += 1;
        } else if (0x440..0x460).contains(&offset) && offset.is_multiple_of(16) {
            let old = self.regs[offset / 4];
            // Real PED is write-one-to-disable, not ordinary RAM.
            let mut status = old & !(value & (PORTSC_PED | PORTSC_PRC | PORTSC_PEC | PORTSC_CSC));
            if value & PORTSC_PR != 0 {
                status |= PORTSC_PED | PORTSC_PRC;
                status &= !PORTSC_PR;
            }
            self.regs[offset / 4] = status | (value & PORTSC_PP);
            return Ok(());
        } else {
            assert_eq!(self.reset_reads, 0, "register programming during reset");
        }
        *self.regs.get_mut(offset / 4).ok_or(XhciError::Access)? = value;
        Ok(())
    }
    fn dma_bus(&self) -> u64 {
        self.bus
    }
    fn dma_len(&self) -> usize {
        self.dma.len()
    }
    fn dma_read_u32(&self, offset: usize) -> Result<u32, XhciError> {
        let mut word = [0u8; 4];
        word.copy_from_slice(self.dma.get(offset..offset + 4).ok_or(XhciError::Access)?);
        Ok(u32::from_le_bytes(word))
    }
    fn dma_write_u32(&mut self, offset: usize, value: u32) -> Result<(), XhciError> {
        self.published.set(false);
        self.dma
            .get_mut(offset..offset + 4)
            .ok_or(XhciError::Access)?
            .copy_from_slice(&value.to_le_bytes());
        Ok(())
    }
    fn dma_read_u64(&self, offset: usize) -> Result<u64, XhciError> {
        let mut word = [0u8; 8];
        word.copy_from_slice(self.dma.get(offset..offset + 8).ok_or(XhciError::Access)?);
        Ok(u64::from_le_bytes(word))
    }
    fn dma_write_u64(&mut self, offset: usize, value: u64) -> Result<(), XhciError> {
        self.published.set(false);
        self.dma
            .get_mut(offset..offset + 8)
            .ok_or(XhciError::Access)?
            .copy_from_slice(&value.to_le_bytes());
        Ok(())
    }
    fn dma_read_bytes(&self, offset: usize, out: &mut [u8]) -> Result<(), XhciError> {
        out.copy_from_slice(
            self.dma
                .get(offset..offset + out.len())
                .ok_or(XhciError::Access)?,
        );
        Ok(())
    }
    fn dma_write_bytes(&mut self, offset: usize, data: &[u8]) -> Result<(), XhciError> {
        self.published.set(false);
        self.dma
            .get_mut(offset..offset + data.len())
            .ok_or(XhciError::Access)?
            .copy_from_slice(data);
        Ok(())
    }
    fn delay_us(&mut self, micros: u32) {
        self.elapsed_ns += u64::from(micros) * 1000;
    }
    fn wait_irq(&mut self, timeout_ns: u64) {
        if let Some(event) = self.on_irq.take() {
            assert!(timeout_ns >= 40_000);
            self.elapsed_ns += 40_000;
            self.complete(event);
            return;
        }
        self.elapsed_ns += timeout_ns;
        if let Some(event) = self.missed_irq.take() {
            self.complete(event);
        }
    }
    fn publish(&self) {
        self.published.set(true);
    }
    fn ack_irq(&mut self) {
        assert_eq!(self.writes.last(), Some(&(0x3020, IMAN_IE | IMAN_IP)));
        assert_ne!(self.regs[0x3038 / 4] & ERDP_EHB as u32, 0);
        self.acks += 1;
        if let Some(event) = self.on_ack.take() {
            self.complete(event);
        }
    }
}

#[test]
fn the_controller_decodes_the_qemu_capability() {
    let controller = Controller::new(FakeSeam::new()).expect("controller");
    let cap = controller.capability();
    assert_eq!(cap.hci_version, 0x0110);
    assert_eq!(cap.max_slots, 32);
    assert_eq!(cap.max_ports, 2);
    assert_eq!(controller.context_size(), 64);
    assert_eq!(controller.slot(), 0);
    assert_eq!(controller.port(), 0);
}

#[test]
fn a_connected_port_reports_its_speed() {
    let mut seam = FakeSeam::new();
    seam.set_port(2, PORTSC_CCS | (3 << 10));
    let mut controller = Controller::new(seam).expect("controller");
    assert_eq!(controller.wait_for_port(2), Ok(2));
    assert_eq!(controller.port(), 2);
    assert_eq!(controller.speed(), 3);
}

#[test]
fn a_disconnected_port_times_out() {
    let mut controller = Controller::new(FakeSeam::new()).expect("controller");
    assert_eq!(controller.wait_for_port(1), Err(XhciError::NoPort));
}

#[test]
fn the_qemu_xhci_identity_is_recorded() {
    assert_eq!(QEMU_XHCI_VENDOR, 0x1b36);
    assert_eq!(QEMU_XHCI_DEVICE, 0x000d);
}

#[test]
fn init_waits_for_reset_and_installs_high_address_dcbaa_and_scratchpads() {
    let mut seam = FakeSeam::new();
    seam.regs[2] = 2 << 27;
    let mut controller = Controller::new(seam).unwrap();
    assert_eq!(controller.scratchpads(), 2);
    controller.init().unwrap();
    let bus = controller.seam.bus;
    assert_eq!(controller.seam.read64(0x70).unwrap(), bus);
    assert_eq!(controller.seam.read64(0x58).unwrap(), (bus + 0x2000) | 1);
    assert_eq!(controller.seam.dma_read_u64(0).unwrap(), bus + 0x7000);
    assert_eq!(controller.seam.dma_read_u64(0x7000).unwrap(), bus + 0x8000);
    assert_eq!(controller.seam.dma_read_u64(0x7008).unwrap(), bus + 0x9000);
    assert!(
        controller
            .seam
            .writes
            .windows(2)
            .any(|pair| { pair == [(0x70, bus as u32), (0x74, (bus >> 32) as u32)] })
    );
    controller.no_op().unwrap();
    let slot = controller.enable_slot().unwrap();
    assert_eq!(slot, 7);
    controller.address_device(slot, 1, 2, 8).unwrap();
}

#[test]
fn retry_resets_software_rings_and_clears_old_events_and_contexts() {
    let mut controller = Controller::new(FakeSeam::new()).unwrap();
    controller.init().unwrap();
    controller.no_op().unwrap();
    controller.enable_slot().unwrap();
    assert_eq!(controller.command.enqueue(), 2);
    controller.init().unwrap();
    assert_eq!(controller.command.enqueue(), 0);
    assert_eq!(controller.event.consumer(), 0);
    assert_eq!(controller.slot(), 0);
    assert_eq!(controller.seam.dma_read_u64(0x3000).unwrap(), 0);
    controller.no_op().unwrap();
}

#[test]
fn power_and_reset_acknowledgment_never_disable_an_enabled_port() {
    let mut seam = FakeSeam::new();
    seam.set_port(1, PORTSC_CCS | PORTSC_PED | (2 << 10));
    let mut controller = Controller::new(seam).unwrap();
    controller.init().unwrap();
    assert_eq!(controller.reset_port(1), Ok(2));
    assert_ne!(controller.seam.regs[0x440 / 4] & PORTSC_PED, 0);
    for (offset, value) in &controller.seam.writes {
        if *offset == 0x440 {
            assert_eq!(value & PORTSC_PED, 0);
        }
    }
}

#[test]
fn unsupported_dma_width_page_size_or_scratchpad_capacity_fails_closed() {
    let mut seam = FakeSeam::new();
    seam.regs[4] &= !1;
    assert!(matches!(Controller::new(seam), Err(XhciError::Capability)));
    let mut seam = FakeSeam::new();
    seam.regs[0x48 / 4] = 2;
    assert_eq!(
        Controller::new(seam).unwrap().init(),
        Err(XhciError::Capability)
    );
    let mut seam = FakeSeam::new();
    seam.regs[2] = 9 << 27;
    assert_eq!(
        Controller::new(seam).unwrap().init(),
        Err(XhciError::Length)
    );
    let mut seam = FakeSeam::new();
    seam.regs[2] = 1 << 21;
    assert_eq!(Controller::new(seam).unwrap().scratchpads(), 32);
}

#[test]
fn vl805_thirty_one_scratchpads_reject_the_old_sixty_four_kib_grant() {
    let mut seam = FakeSeam::new();
    seam.regs[2] = 31 << 27;
    let mut controller = Controller::new(seam).unwrap();
    assert_eq!(controller.scratchpads(), 31);
    assert_eq!(controller.required_dma_len(), 159_744);
    assert_eq!(controller.seam.dma_len(), 65_536);
    assert_eq!(controller.init(), Err(XhciError::Length));
    assert!(
        controller.seam.writes.is_empty(),
        "reject before touching hardware"
    );
}

#[test]
fn vl805_thirty_one_scratchpads_fit_the_pi_grant_and_preserve_every_pointer() {
    let mut seam = FakeSeam::new();
    seam.regs[2] = 31 << 27;
    seam.regs[4] = 1; // Live VL805: AC64, 32-byte contexts.
    seam.dma = std::vec![0xff; 256 * 1024].into_boxed_slice();
    let mut controller = Controller::new(seam).unwrap();
    assert_eq!(controller.required_dma_len(), 0x27_000);
    assert_eq!(controller.context_size(), 32);
    controller.init().unwrap();
    let bus = controller.seam.bus;
    let array = controller.seam.dma_read_u64(DCBAAP_OFFSET).unwrap();
    assert_eq!(array, bus + SCRATCHPAD_OFFSET as u64);
    let mut previous_end = bus + 0x8000;
    for index in 0..31 {
        let pointer = controller
            .seam
            .dma_read_u64(SCRATCHPAD_OFFSET + index * 8)
            .unwrap();
        assert_eq!(pointer, bus + 0x8000 + index as u64 * DMA_PAGE as u64);
        assert_eq!(pointer, previous_end, "scratchpad pages must not overlap");
        assert!(pointer.is_multiple_of(DMA_PAGE as u64));
        assert!(
            pointer > u64::from(u32::MAX),
            "preserve high bus-address bits"
        );
        previous_end = pointer + DMA_PAGE as u64;
        assert!(previous_end <= bus + controller.required_dma_len() as u64);
        let start = (pointer - bus) as usize;
        assert!(
            controller.seam.dma[start..start + DMA_PAGE]
                .iter()
                .all(|&byte| byte == 0)
        );
    }
    assert_eq!(previous_end, bus + controller.required_dma_len() as u64);
    assert!(previous_end <= bus + controller.seam.dma_len() as u64);
    assert!(
        controller.seam.dma[controller.required_dma_len()..]
            .iter()
            .all(|&byte| byte == 0xff),
        "initialization must not write beyond the calculated layout"
    );
    controller.no_op().unwrap();
    let slot = controller.enable_slot().unwrap();
    controller.address_device(slot, 1, 2, 8).unwrap();
}

#[test]
fn dma_sizing_handles_zero_scratchpads_and_multi_page_pointer_arrays() {
    let controller = Controller::new(FakeSeam::new()).unwrap();
    assert_eq!(controller.required_dma_len(), MIN_DMA_LEN);
    let mut seam = FakeSeam::new();
    seam.regs[2] = (31 << 27) | (31 << 21); // Maximum 10-bit scratchpad count.
    let controller = Controller::new(seam).unwrap();
    assert_eq!(controller.scratchpads(), 1023);
    assert_eq!(controller.scratchpad_buffers_offset(), 0x9000);
    assert_eq!(controller.required_dma_len(), 0x9000 + 1023 * DMA_PAGE);
}

#[test]
fn ep0_evaluate_context_uses_the_output_context_and_preserves_dequeue() {
    let mut controller = Controller::new(FakeSeam::new()).unwrap();
    controller.init().unwrap();
    let slot = controller.enable_slot().unwrap();
    controller.address_device(slot, 1, 1, 8).unwrap();
    let ep0 = DEVICE_CONTEXT_OFFSET + controller.context_size();
    controller
        .seam
        .dma_write_u32(ep0 + 4, (8 << 16) | 0x26)
        .unwrap();
    controller
        .seam
        .dma_write_u64(ep0 + 8, 0x4_0610_c021)
        .unwrap();
    controller.update_ep0_packet_size(64).unwrap();
    assert_eq!(
        controller
            .seam
            .dma_read_u32(INPUT_CONTEXT_OFFSET + 4)
            .unwrap(),
        2
    );
    let input_ep0 = INPUT_CONTEXT_OFFSET + 2 * controller.context_size();
    assert_eq!(
        controller.seam.dma_read_u32(input_ep0 + 4).unwrap(),
        (64 << 16) | 0x26
    );
    assert_eq!(
        controller.seam.dma_read_u64(input_ep0 + 8).unwrap(),
        0x4_0610_c021
    );
}

#[test]
fn transfers_preserve_setup_and_stage_directions_and_route_via_doorbells() {
    let mut controller = Controller::new(FakeSeam::new()).unwrap();
    controller.init().unwrap();
    let slot = controller.enable_slot().unwrap();
    controller.address_device(slot, 1, 2, 8).unwrap();
    let mut data = [0; 4];
    assert_eq!(
        controller.control([0x80, 0, 0, 0, 0, 0, 4, 0], &mut data, ControlDirection::In),
        Ok(4)
    );
    assert_eq!(
        controller.control(
            [0x21, 9, 0, 0, 0, 0, 4, 0],
            &mut data,
            ControlDirection::Out
        ),
        Ok(4)
    );
    controller
        .control_no_data([0, 9, 1, 0, 0, 0, 0, 0])
        .unwrap();
    controller.interrupt_in(8).unwrap();
    let normal = crate::ring::read_trb(&controller.seam, EP1_RING_OFFSET).unwrap();
    assert_eq!(
        normal.control >> 16,
        0,
        "Normal TRB has no slot/endpoint fields"
    );
    assert_eq!(
        normal.parameter,
        controller.seam.bus + INTERRUPT_BUFFER_OFFSET as u64
    );
    assert!(
        controller
            .seam
            .writes
            .contains(&(0x201c, u32::from(EP1_DCI)))
    );
}

#[test]
fn hub_and_child_keep_private_contexts_rings_and_descriptor_selected_endpoint() {
    let mut controller = Controller::new(FakeSeam::new()).unwrap();
    controller.init().unwrap();
    let hub = controller.enable_slot().unwrap();
    controller.address_device(hub, 1, 3, 64).unwrap();
    controller.configure_hub(3, 2).unwrap();
    let stride = controller.context_size();
    assert_eq!(
        controller
            .seam
            .dma_read_u32(INPUT_CONTEXT_OFFSET + stride)
            .unwrap(),
        (1 << 27) | (1 << 26) | (3 << 20)
    );
    assert_eq!(
        controller
            .seam
            .dma_read_u32(INPUT_CONTEXT_OFFSET + stride + 4)
            .unwrap(),
        (3 << 24) | (1 << 16)
    );
    assert_eq!(
        controller
            .seam
            .dma_read_u32(INPUT_CONTEXT_OFFSET + stride + 8)
            .unwrap(),
        2 << 16
    );
    let hub_topology = controller.topology();
    let child = controller.enable_slot().unwrap();
    assert_ne!(child, hub);
    controller
        .address_routed_device(child, hub_topology.child(hub, 2, 1).unwrap(), 8)
        .unwrap();
    assert_eq!(controller.output, MIN_DMA_LEN);
    let child_ring = controller.ep0.offset();
    assert_eq!(child_ring, MIN_DMA_LEN + 0x800);
    assert_eq!(
        controller.seam.dma_read_u64(usize::from(hub) * 8).unwrap(),
        controller.seam.bus + DEVICE_CONTEXT_OFFSET as u64
    );
    assert_eq!(
        controller
            .seam
            .dma_read_u64(usize::from(child) * 8)
            .unwrap(),
        controller.seam.bus + MIN_DMA_LEN as u64
    );
    controller
        .control_no_data([0, 9, 1, 0, 0, 0, 0, 0])
        .unwrap();
    assert_eq!(controller.ep0.enqueue(), 2);
    controller.select_device(hub).unwrap();
    assert_eq!(controller.ep0.enqueue(), 0);
    controller
        .control_no_data([0, 9, 1, 0, 0, 0, 0, 0])
        .unwrap();
    controller.select_device(child).unwrap();
    assert_eq!(controller.ep0.enqueue(), 2);
    controller
        .configure_interrupt_endpoint(0x83, 8, 10)
        .unwrap();
    assert_eq!(controller.interrupt_dci(), 7);
    assert_eq!(
        controller
            .seam
            .dma_read_u32(INPUT_CONTEXT_OFFSET + 4)
            .unwrap(),
        1 | (1 << 7)
    );
    let stride = controller.context_size();
    assert_eq!(
        controller
            .seam
            .dma_read_u32(INPUT_CONTEXT_OFFSET + stride)
            .unwrap(),
        (7 << 27) | (1 << 20) | 2
    );
    assert_eq!(
        controller
            .seam
            .dma_read_u32(INPUT_CONTEXT_OFFSET + stride + 8)
            .unwrap(),
        u32::from(hub) | (2 << 8)
    );
    assert_eq!(
        controller
            .seam
            .dma_read_u64(INPUT_CONTEXT_OFFSET + 8 * stride + 8)
            .unwrap(),
        (controller.seam.bus + EP1_RING_OFFSET as u64) | 1
    );
    controller.interrupt_in(8).unwrap();
    assert!(
        controller
            .seam
            .writes
            .contains(&(0x2000 + usize::from(child) * 4, 7))
    );
    assert_eq!(controller.ep1.enqueue(), 1);
    let sibling = controller.enable_slot().unwrap();
    controller.disable_slot(sibling).unwrap();
    assert_eq!(controller.interrupt_slot, child);
    assert_eq!(controller.ep1.enqueue(), 1);
    controller.disable_slot(child).unwrap();
    assert_eq!(controller.ep1.enqueue(), 0);
    assert_eq!(
        controller.seam.dma_read_u32(EP1_RING_OFFSET + 12).unwrap(),
        0
    );
    assert_eq!(
        controller
            .seam
            .dma_read_u64(usize::from(child) * 8)
            .unwrap(),
        0
    );
    assert!(controller.select_device(child).is_err());
    controller.select_device(hub).unwrap();
    assert_eq!(controller.ep0.enqueue(), 2);
}

#[test]
fn hub_control_does_not_consume_a_pending_keyboard_completion() {
    let mut controller = Controller::new(FakeSeam::new()).unwrap();
    controller.init().unwrap();
    let hub = controller.enable_slot().unwrap();
    controller.address_device(hub, 1, 3, 64).unwrap();
    controller.configure_hub(3, 0).unwrap();
    let location = controller.topology().child(hub, 2, 1).unwrap();
    let child = controller.enable_slot().unwrap();
    controller
        .address_routed_device(child, location, 8)
        .unwrap();
    controller
        .configure_interrupt_endpoint(0x83, 8, 10)
        .unwrap();
    let event_offset = EVENT_RING_OFFSET + controller.seam.events * 16;
    crate::ring::write_trb(
        &mut controller.seam,
        event_offset,
        Trb {
            parameter: 0,
            status: 1 << 24,
            control: (32 << 10) | (7 << 16) | (u32::from(child) << 24) | 1,
        },
    )
    .unwrap();
    controller.seam.events += 1;
    controller.select_device(hub).unwrap();
    let before = controller.seam.elapsed_ns;
    controller
        .control_no_data([0x23, 1, 16, 0, 2, 0, 0, 0])
        .unwrap();
    assert!(controller.deferred_interrupt.is_some());
    controller.select_device(child).unwrap();
    let event = controller.poll_event().unwrap().unwrap();
    assert_eq!((event.slot(), event.endpoint()), (child, 7));
    assert!(controller.poll_event().unwrap().is_none());
    assert_eq!(
        controller.seam.elapsed_ns, before,
        "hub reply already queued"
    );
}

#[test]
fn consume_completion_immediately_after_irq_wait() {
    let mut hc = Controller::new(FakeSeam::new()).unwrap();
    hc.init().unwrap();
    let before = hc.seam.elapsed_ns;
    let acks = hc.seam.acks;
    hc.seam.on_irq = Some(Trb {
        parameter: 64,
        status: 1 << 24,
        control: 34 << 10,
    });
    let event = hc.wait_event(|event| event.parameter == 64).unwrap();
    assert_eq!(event.parameter, 64);
    assert_eq!(hc.seam.acks, acks + 1);
    assert!(hc.poll_event().unwrap().is_none());
    assert_eq!(hc.seam.elapsed_ns - before, 40_000);
}

#[test]
fn keyboard_completion_survives_irq_rearm() {
    let mut hc = Controller::new(FakeSeam::new()).unwrap();
    hc.init().unwrap();
    let slot = hc.enable_slot().unwrap();
    hc.address_device(slot, 1, 3, 64).unwrap();
    hc.configure_interrupt_endpoint(0x83, 8, 10).unwrap();
    let key = |parameter| Trb {
        parameter,
        status: 1 << 24,
        control: (32 << 10) | (7 << 16) | (u32::from(slot) << 24),
    };
    let before = hc.seam.elapsed_ns;
    // A keyboard completion shares the ring with the command response.
    // Preserve the key until the command waiter hands control back.
    hc.seam.complete(key(16));
    hc.enable_slot().unwrap();
    assert_eq!(hc.poll_event().unwrap().unwrap().parameter, 16);
    assert!(hc.poll_event().unwrap().is_none());
    assert_eq!(hc.seam.elapsed_ns, before, "command reply already queued");

    hc.select_device(slot).unwrap();
    // Publish the next key during acknowledgement of a port status
    // change at the last ring entry. No second IRQ will arrive.
    while hc.event.consumer() < RING_TRBS - 1 {
        let offset = u64::from(hc.event.consumer()) * 16;
        hc.seam.complete(key(offset));
        assert_eq!(hc.wait_interrupt().unwrap().parameter, offset);
    }
    let acks = hc.seam.acks;
    hc.seam.complete(Trb {
        control: 34 << 10,
        ..key(0)
    });
    hc.seam.on_ack = Some(key(1024));
    assert_eq!(hc.wait_interrupt().unwrap().parameter, 1024);
    assert_eq!(hc.seam.acks, acks + 2);
    assert_eq!(hc.event.consumer(), 1);
    assert!(!hc.event.cycle());
    assert_eq!(
        hc.seam.regs[0x3038 / 4],
        (hc.seam.bus + EVENT_RING_OFFSET as u64 + 16) as u32 | ERDP_EHB as u32
    );
    assert_eq!(hc.seam.elapsed_ns, before, "completion during rearm");
    hc.seam.missed_irq = Some(key(1040));
    assert_eq!(hc.wait_interrupt().unwrap().parameter, 1040);
    assert_eq!(hc.seam.elapsed_ns - before, 1_000_000);
    assert!(hc.poll_event().unwrap().is_none());
    assert_eq!(hc.seam.acks, acks + 3);
}

#[test]
fn additional_device_bank_requires_extra_dma_without_touching_scratchpads() {
    let mut seam = FakeSeam::new();
    seam.regs[2] = 31 << 27;
    seam.dma = std::vec![0; 159_744].into_boxed_slice();
    let mut controller = Controller::new(seam).unwrap();
    controller.init().unwrap();
    let hub = controller.enable_slot().unwrap();
    controller.address_device(hub, 1, 3, 64).unwrap();
    controller.configure_hub(3, 0).unwrap();
    let child = controller.enable_slot().unwrap();
    assert_eq!(
        controller.address_routed_device(child, controller.topology().child(hub, 1, 1).unwrap(), 8),
        Err(XhciError::Length)
    );
    assert_eq!(controller.slot(), hub);
    assert_eq!(
        controller
            .seam
            .dma_read_u64(SCRATCHPAD_OFFSET + 30 * 8)
            .unwrap(),
        controller.seam.bus + 0x26000
    );
    let mut expanded = controller.seam.dma.to_vec();
    expanded.resize(256 * 1024, 0xff);
    controller.seam.dma = expanded.into_boxed_slice();
    controller
        .address_routed_device(child, controller.topology().child(hub, 1, 1).unwrap(), 8)
        .unwrap();
    assert_eq!(controller.output, 0x27000);
    assert_eq!(controller.ep0.offset(), 0x27800);
    for index in 0..31 {
        assert_eq!(
            controller
                .seam
                .dma_read_u64(SCRATCHPAD_OFFSET + index * 8)
                .unwrap(),
            controller.seam.bus + 0x8000 + index as u64 * 4096
        );
    }
}

#[test]
fn pi_scratchpads_and_three_live_devices_keep_independent_dma_and_nearest_tt() {
    let mut seam = FakeSeam::new();
    seam.regs[2] = 31 << 27;
    seam.regs[4] = 1; // Live VL805: 32-byte contexts and high DMA addresses.
    seam.dma = std::vec![0; 256 * 1024].into_boxed_slice();
    let mut controller = Controller::new(seam).unwrap();
    controller.init().unwrap();
    let via = controller.enable_slot().unwrap();
    controller.address_device(via, 1, 3, 64).unwrap();
    controller.configure_hub(4, 3).unwrap();
    let apple_location = controller.topology().child(via, 3, 3).unwrap();
    let apple = controller.enable_slot().unwrap();
    controller
        .address_routed_device(apple, apple_location, 64)
        .unwrap();
    controller.configure_hub(3, 3).unwrap();
    let keyboard_location = controller.topology().child(apple, 2, 1).unwrap();
    let keyboard = controller.enable_slot().unwrap();
    controller
        .address_routed_device(keyboard, keyboard_location, 8)
        .unwrap();
    for (slot, output, ring) in [
        (via, DEVICE_CONTEXT_OFFSET, EP0_RING_OFFSET),
        (apple, 0x27000, 0x27800),
        (keyboard, 0x28000, 0x28800),
    ] {
        controller.select_device(slot).unwrap();
        assert_eq!((controller.output, controller.ep0.offset()), (output, ring));
        assert_eq!(
            controller.seam.dma_read_u64(usize::from(slot) * 8).unwrap(),
            controller.seam.bus + output as u64
        );
        controller
            .control_no_data([0, 9, 1, 0, 0, 0, 0, 0])
            .unwrap();
    }
    for slot in [via, apple, keyboard] {
        controller.select_device(slot).unwrap();
        assert_eq!(controller.ep0.enqueue(), 2);
    }
    controller
        .configure_interrupt_endpoint(0x81, 8, 10)
        .unwrap();
    assert_eq!(
        controller
            .seam
            .dma_read_u32(INPUT_CONTEXT_OFFSET + 32)
            .unwrap(),
        (3 << 27) | (1 << 20) | 0x23
    );
    assert_eq!(
        controller
            .seam
            .dma_read_u32(INPUT_CONTEXT_OFFSET + 40)
            .unwrap(),
        u32::from(apple) | (2 << 8)
    );
    for index in 0..31 {
        assert_eq!(
            controller
                .seam
                .dma_read_u64(SCRATCHPAD_OFFSET + index * 8)
                .unwrap(),
            controller.seam.bus + 0x8000 + index as u64 * 4096
        );
    }
}
