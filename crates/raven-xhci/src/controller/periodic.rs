// SPDX-License-Identifier: BSD-3-Clause
//! Isochronous and interrupt endpoints. One TD per service opportunity. xHC Configure
//! Endpoint admits periodic bandwidth; only the host owns transfer DMA.
use super::*;
use raven_usb_core::{
    EndpointAddress,
    claims::{Claim, Claims},
};

const DEPTH: usize = 32;
const STRIDE: usize = 1024;

/// Negotiated service interval in 125 us units (USB 2.0 table 9-13).
pub fn interval(speed: u8, b_interval: u8) -> Result<u32, XhciError> {
    let exponent = match (speed, b_interval) {
        (1, 1..=16) => b_interval + 2,
        (3, 1..=16) => b_interval - 1,
        _ => return Err(XhciError::Unsupported),
    };
    if exponent > 15 {
        return Err(XhciError::Unsupported);
    }
    Ok(1 << exponent)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Handle(u64);

pub(super) struct Pipe {
    pub(super) slot: u8,
    dci: u8,
    id: u64,
    ring: ProducerRing,
    end: usize,
    stride: usize,
    max: usize,
    head: usize,
    queued: usize,
    lengths: [usize; DEPTH],
    done: [Option<Trb>; DEPTH],
    stopped: bool,
    underruns: u64,
    interrupt: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Completion {
    pub code: u8,
    pub actual: usize,
    pub underruns: u64,
}

impl<S: Seam> Controller<S> {
    /// Cancel one pipe without resetting other interfaces. Any failed stop/drop
    /// leaves the DMA reservation quarantined until Disable Slot or HC reset.
    pub fn close_iso(&mut self, h: Handle) -> Result<(), XhciError> {
        let pipe = self
            .periodic
            .iter_mut()
            .find(|p| p.id == h.0)
            .ok_or(XhciError::Access)?;
        pipe.stopped = true;
        let (slot, dci) = (pipe.slot, pipe.dci);
        self.select_device(slot)?;
        self.command(Trb {
            parameter: 0,
            status: 0,
            control: (15 << 10) | (u32::from(dci) << 16) | (u32::from(slot) << 24),
        })?;
        let last = self
            .periodic
            .iter()
            .filter(|p| p.slot == slot && p.id != h.0)
            .map(|p| p.dci)
            .max()
            .unwrap_or(1)
            .max(if self.interrupt_slot == slot {
                self.interrupt_dci
            } else {
                1
            });
        let mut ctx = [0; MAX_INPUT_CONTEXT];
        let stride = self.context_size;
        ctx[..4].copy_from_slice(&(1u32 << dci).to_le_bytes());
        ctx[4] = 1;
        ctx[stride..stride + 4].copy_from_slice(&(u32::from(last) << 27).to_le_bytes());
        encode_topology(stride, self.topology, &mut ctx)?;
        self.seam
            .dma_write_bytes(INPUT_CONTEXT_OFFSET, &ctx[..input_context_size(stride)])?;
        self.command(
            Trb::configure_endpoint(slot, self.dma(INPUT_CONTEXT_OFFSET))
                .ok_or(XhciError::Slot(slot))?,
        )?;
        self.periodic.retain(|p| p.id != h.0);
        Ok(())
    }
    pub(super) fn periodic_floor(&self) -> usize {
        self.periodic
            .iter()
            .map(|p| p.ring.offset())
            .min()
            .unwrap_or(self.seam.dma_len())
    }
    pub(super) fn last_endpoint(&self, slot: u8) -> u8 {
        self.periodic
            .iter()
            .filter(|p| p.slot == slot)
            .map(|p| p.dci)
            .max()
            .unwrap_or(1)
            .max(if self.interrupt_slot == slot {
                self.interrupt_dci
            } else {
                1
            })
    }

    /// Begin scheduling an endpoint of an exclusively claimed alternate.
    pub fn open_iso(
        &mut self,
        claims: &Claims,
        claim: &Claim,
        alt: u8,
        address: u8,
    ) -> Result<Handle, XhciError> {
        self.open_periodic(claims, claim, alt, address, false)
    }

    /// Open an independent interrupt IN pipe without touching the boot keyboard.
    pub fn open_interrupt_in(
        &mut self,
        claims: &Claims,
        claim: &Claim,
        alt: u8,
        address: u8,
    ) -> Result<Handle, XhciError> {
        if address & 128 == 0 {
            return Err(XhciError::Unsupported);
        }
        self.open_periodic(claims, claim, alt, address, true)
    }

    fn open_periodic(
        &mut self,
        claims: &Claims,
        claim: &Claim,
        alt: u8,
        address: u8,
        interrupt: bool,
    ) -> Result<Handle, XhciError> {
        let ep = claims
            .interface(claim, alt)
            .and_then(|i| i.endpoint(EndpointAddress::from_byte(address)?))
            .ok_or(XhciError::Access)?;
        let slot = claim.slot();
        self.select_device(slot)?;
        let dci = ep.address.dci();
        let max = usize::from(ep.max_packet_size);
        if ep.attributes & 3 != if interrupt { 3 } else { 1 }
            || ep.additional != 0
            || max == 0
            || max > STRIDE
            || (self.speed == 1 && max > 1023)
            || self.periodic.iter().any(|p| p.slot == slot && p.dci == dci)
            || (slot == self.interrupt_slot && dci == self.interrupt_dci)
        {
            return Err(XhciError::Unsupported);
        }
        let exp = match (interrupt, self.speed) {
            (true, 1) if max <= 64 && ep.interval != 0 => (u32::from(ep.interval) * 8).ilog2(),
            (true, 1) => return Err(XhciError::Unsupported),
            _ => interval(self.speed, ep.interval)?.trailing_zeros(),
        };
        // Pack banks down from the DMA ceiling, device contexts grow upwards.
        // Power-of-two payload strides keep each TD inside one physical page.
        let payload = max.next_power_of_two();
        let bank = (1024 + DEPTH * payload).next_multiple_of(DMA_PAGE);
        let start = self.required_dma_len()
            + self.devices.iter().rposition(Option::is_some).unwrap_or(0) * DEVICE_PAGE;
        let base = (start..self.seam.dma_len())
            .step_by(DMA_PAGE)
            .rev()
            .find(|&b| {
                b + bank <= self.seam.dma_len()
                    && !self
                        .periodic
                        .iter()
                        .any(|p| b < p.end && b + bank > p.ring.offset())
            })
            .ok_or(XhciError::Length)?;
        if self.dma(base) % DMA_PAGE as u64 != 0 {
            return Err(XhciError::Capability);
        }
        let ring = ProducerRing::new(base, DEPTH as u16 + 1)?;
        for offset in (base..base + (DEPTH + 1) * 16).step_by(8) {
            self.seam.dma_write_u64(offset, 0)?;
        }
        ring.init(&mut self.seam)?;
        let id = self.next_pipe.checked_add(1).ok_or(XhciError::Length)?;
        let stride = self.context_size;
        let mut ctx = [0; MAX_INPUT_CONTEXT];
        let last = self.last_endpoint(slot).max(dci);
        ctx[4..8].copy_from_slice(&(1u32 | 1 << dci).to_le_bytes());
        ctx[stride..stride + 4].copy_from_slice(&(u32::from(last) << 27).to_le_bytes());
        encode_topology(stride, self.topology, &mut ctx)?;
        let e = (usize::from(dci) + 1) * stride;
        let kind = if interrupt {
            7u32
        } else if address & 128 != 0 {
            5
        } else {
            1
        };
        let retry = if interrupt { 3 << 1 } else { 0 };
        ctx[e..e + 4].copy_from_slice(&(exp << 16).to_le_bytes());
        ctx[e + 4..e + 8]
            .copy_from_slice(&(retry | (kind << 3) | ((max as u32) << 16)).to_le_bytes());
        ctx[e + 8..e + 16].copy_from_slice(&(self.dma(base) | 1).to_le_bytes());
        ctx[e + 16..e + 20].copy_from_slice(&((max as u32) * 0x10001).to_le_bytes());
        self.seam
            .dma_write_bytes(INPUT_CONTEXT_OFFSET, &ctx[..input_context_size(stride)])?;
        self.next_pipe = id;
        // Reserve before publication. Ambiguous command timeouts quarantine the bank.
        self.periodic.push(Pipe {
            interrupt,
            slot,
            dci,
            id,
            ring,
            max,
            end: base + bank,
            stride: payload,
            head: 0,
            queued: 0,
            lengths: [0; DEPTH],
            done: [None; DEPTH],
            stopped: true,
            underruns: 0,
        });
        let cmd = Trb::configure_endpoint(slot, self.dma(INPUT_CONTEXT_OFFSET))
            .ok_or(XhciError::Slot(slot))?;
        if let Err(err) = self.command(cmd) {
            if matches!(err, XhciError::Completion(_)) {
                self.periodic.pop();
            }
            return Err(err);
        }
        self.periodic.last_mut().unwrap().stopped = false;
        Ok(Handle(id))
    }

    /// Queue IN with `None`, or OUT with a complete payload.
    pub fn submit_iso(&mut self, h: &Handle, out: Option<&[u8]>) -> Result<(), XhciError> {
        let p = self
            .periodic
            .iter_mut()
            .find(|p| p.id == h.0 && !p.stopped)
            .ok_or(XhciError::Access)?;
        if p.queued == DEPTH {
            return Err(XhciError::RingFull);
        }
        if out.is_some() != (p.dci & 1 == 0) {
            return Err(XhciError::Access);
        }
        let n = out.map_or(p.max, <[u8]>::len);
        if n > p.max {
            return Err(XhciError::Length);
        }
        let i = (p.head + p.queued) % DEPTH;
        let offset = p.ring.offset() + 1024 + i * p.stride;
        if let Some(data) = out {
            self.seam.dma_write_bytes(offset, data)?;
        }
        let trb = Trb {
            parameter: self.seam.dma_bus() + offset as u64,
            status: n as u32,
            // Isoch, SIA, IOC, ISP for short IN; never stamp slot or DCI in a TD.
            control: if p.interrupt {
                (1 << 10) | (1 << 5) | 4
            } else {
                (5 << 10) | (1 << 31) | (1 << 5) | if out.is_none() { 4 } else { 0 }
            },
        };
        p.stopped = true;
        let index = p.ring.push(&mut self.seam, trb)?;
        debug_assert_eq!(usize::from(index), i);
        p.lengths[i] = n;
        p.queued += 1;
        let (slot, dci) = (p.slot, p.dci);
        self.seam.publish();
        self.ring_doorbell(slot, u32::from(dci))?;
        self.periodic
            .iter_mut()
            .find(|p| p.id == h.0)
            .unwrap()
            .stopped = false;
        Ok(())
    }

    pub(super) fn route_periodic(&mut self, event: Trb) -> Result<bool, XhciError> {
        if event.kind() != TrbType::TransferEvent {
            return Ok(false);
        }
        let Some(p) = self
            .periodic
            .iter_mut()
            .find(|p| p.slot == event.slot() && p.dci == event.endpoint())
        else {
            return Ok(false);
        };
        if p.stopped {
            return Ok(true);
        }
        if matches!(event.completion_code(), 14 | 15) {
            p.underruns = p.underruns.saturating_add(1);
            return Ok(true);
        }
        let offset = event
            .parameter
            .checked_sub(self.seam.dma_bus() + p.ring.offset() as u64)
            .ok_or(XhciError::Access)?;
        if offset >= DEPTH as u64 * 16 || offset % 16 != 0 {
            return Err(XhciError::Access);
        }
        let i = offset as usize / 16;
        if (i + DEPTH - p.head) % DEPTH >= p.queued || p.done[i].is_some() {
            return Err(XhciError::Access);
        }
        p.done[i] = Some(event);
        Ok(true)
    }

    /// Drain all controller completions before sleeping. Keep other endpoints' events.
    pub fn service_periodic(&mut self, timeout_ns: u64) -> Result<(), XhciError> {
        for i in 0..RING_TRBS {
            let mut next = self.poll_hardware_event()?;
            if i == 0 && next.is_none() && timeout_ns != 0 {
                self.seam.wait_irq(timeout_ns);
                next = self.poll_hardware_event()?;
            }
            let Some(event) = next else { break };
            self.defer_interrupt(event)?;
        }
        Ok(())
    }

    pub fn reap_iso(
        &mut self,
        h: &Handle,
        input: &mut [u8],
    ) -> Result<Option<Completion>, XhciError> {
        let p = self
            .periodic
            .iter_mut()
            .find(|p| p.id == h.0 && !p.stopped)
            .ok_or(XhciError::Access)?;
        let i = p.head;
        let Some(event) = p.done[i] else {
            return Ok(None);
        };
        let code = event.completion_code();
        let actual = if matches!(code, 1 | 13) {
            p.lengths[i]
                .checked_sub((event.status & 0xff_ffff) as usize)
                .ok_or(XhciError::Length)?
        } else {
            0
        };
        if p.dci & 1 != 0 && actual > 0 {
            let dst = input.get_mut(..actual).ok_or(XhciError::Length)?;
            self.seam.acquire();
            self.seam
                .dma_read_bytes(p.ring.offset() + 1024 + i * p.stride, dst)?;
        }
        p.done[i] = None;
        p.head = (i + 1) % DEPTH;
        p.queued -= 1;
        Ok(Some(Completion {
            code,
            actual,
            underruns: p.underruns,
        }))
    }
}
