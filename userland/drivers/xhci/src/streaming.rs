// SPDX-License-Identifier: BSD-3-Clause
//! Audio class binding for a controller-managed interface.
use raven_usb_audio::{PcmFormat, cadence::Cadence, function::Alternate};
use raven_usb_core::{
    claims::{Claim, Claims},
    set_interface,
};
use raven_xhci::{
    ControlDirection, Controller, Seam, XhciError,
    controller::periodic::{Handle, interval},
};

pub struct Stream {
    pipe: Handle,
    feedback: Option<Handle>,
    cadence: Cadence,
    pub format: PcmFormat,
    pub completed: u64,
    pub missed: u64,
    pub underruns: u64,
    high_speed: bool,
    claim: Claim,
}

type Result<T> = core::result::Result<T, XhciError>;

/// Location-based identity for devices without a usable serial string.
/// Slot numbers and enumeration order are transient. Zero denotes default.
pub fn identity<S: Seam>(
    c: &Controller<S>,
    device: &raven_usb_core::DeviceDescriptor,
    interface: u8,
) -> u64 {
    let path = c.topology();
    let mut id = 0xcbf29ce484222325u64;
    for n in [
        u32::from(device.vendor_id),
        u32::from(device.product_id),
        u32::from(path.root_port),
        path.route,
        u32::from(interface),
    ] {
        for b in n.to_le_bytes() {
            id = (id ^ u64::from(b)).wrapping_mul(0x100000001b3);
        }
    }
    id.max(1)
}

/// Read only the clock source referenced by this terminal. Request the
/// count first so the transfer length stays within the EP0 allocation.
pub fn read_rates<S: Seam>(c: &mut Controller<S>, alt: &mut Alternate) -> Result<()> {
    let Some(clock) = alt.clock else {
        return Ok(());
    };
    alt.rates.clear();
    let mut req = [0xa1, 2, 0, 1, alt.control, clock, 2, 0];
    let mut count = [0; 2];
    if c.control(req, &mut count, ControlDirection::In)? != 2 {
        return Err(XhciError::Length);
    }
    let n = u16::from_le_bytes(count);
    if !(1..=128).contains(&n) {
        return Err(XhciError::Length);
    }
    let len = 2 + 12 * n;
    req[6..].copy_from_slice(&len.to_le_bytes());
    let mut data = alloc::vec![0;usize::from(len)];
    if c.control(req, &mut data, ControlDirection::In)? != data.len() || data[..2] != count {
        return Err(XhciError::Length);
    }
    alt.clock_ranges(&data).ok_or(XhciError::Unsupported)
}

fn clock_rate<S: Seam>(c: &mut Controller<S>, alt: &Alternate, clock: u8, hz: u32) -> Result<()> {
    let mut req = [0xa1, 1, 0, 1, alt.control, clock, 4, 0];
    let mut data = [0; 4];
    if c.control(req, &mut data, ControlDirection::In)? != 4 {
        return Err(XhciError::Length);
    }
    if u32::from_le_bytes(data) == hz {
        return Ok(());
    }
    if !alt.writable_rate {
        return Err(XhciError::Unsupported);
    }
    req[0] = 0x21;
    c.control(req, &mut hz.to_le_bytes(), ControlDirection::Out)?;
    req[0] = 0xa1;
    if c.control(req, &mut data, ControlDirection::In)? != 4 || u32::from_le_bytes(data) != hz {
        return Err(XhciError::Unsupported);
    }
    Ok(())
}

pub fn open<S: Seam>(
    c: &mut Controller<S>,
    claims: &mut Claims,
    slot: u8,
    alt: &Alternate,
    hz: u32,
) -> Result<Stream> {
    c.select_device(slot)?;
    let ep = alt.endpoint;
    let high_speed = c.speed() == 3;
    let period = interval(c.speed(), ep.interval)?;
    let format = alt.negotiate(hz, period).ok_or(XhciError::Unsupported)?;
    let cadence = Cadence::new(format, period, ep.max_packet_size).ok_or(XhciError::Unsupported)?;
    if !alt.capture() && ep.attributes & 12 == 4 && alt.feedback.is_none() {
        return Err(XhciError::Unsupported);
    }
    let claim = claims.claim(slot, alt.interface).ok_or(XhciError::Access)?;
    let setup = || set_interface(alt.interface, alt.alternate).to_bytes();
    let mut handles = alloc::vec::Vec::new();
    let result = (|| {
        let addr = ep.address.to_byte();
        handles.push(c.open_iso(claims, &claim, alt.alternate, addr)?);
        if let Some(fb) = alt.feedback {
            handles.push(c.open_iso(claims, &claim, alt.alternate, fb.address.to_byte())?);
        }
        // UAC2 controls the clock while the streaming alternate is idle.
        // UAC1 sample-rate requests instead target an enabled endpoint.
        if let Some(clock) = alt.clock {
            clock_rate(c, alt, clock, hz)?;
        }
        c.control_no_data(setup())?;
        if alt.clock.is_none() && alt.writable_rate {
            let mut data = hz.to_le_bytes();
            let mut req = [0x22, 1, 0, 1, addr, 0, 3, 0];
            let n = 3;
            c.control(req, &mut data[..n], ControlDirection::Out)?;
            req[0] |= 0x80;
            req[1] = 0x81;
            let mut actual = [0; 4];
            if c.control(req, &mut actual[..n], ControlDirection::In)? != n || actual != data {
                return Err(XhciError::Unsupported);
            }
        } else if alt.clock.is_none()
            && (alt.rates.len() != 1 || alt.rates[0].min != alt.rates[0].max)
        {
            return Err(XhciError::Unsupported);
        }
        if alt.lock_ms > 100 {
            return Err(XhciError::Unsupported);
        }
        if alt.lock_ms > 0 {
            c.delay_ms(u32::from(alt.lock_ms));
        }
        if let Some(fb) = handles.get(1) {
            for _ in 0..4 {
                c.submit_iso(fb, None)?;
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        for h in handles {
            let _ = c.close_iso(h);
        }
        let _ = c.control_no_data(set_interface(alt.interface, 0).to_bytes());
        claims.release(claim);
        return Err(e);
    }
    let pipe = handles.remove(0);
    Ok(Stream {
        pipe,
        feedback: handles.pop(),
        format,
        cadence,
        completed: 0,
        missed: 0,
        underruns: 0,
        high_speed,
        claim,
    })
}

impl Stream {
    pub fn queue_output<S: Seam>(
        &mut self,
        c: &mut Controller<S>,
        mut fill: impl FnMut(&mut [u8]),
    ) -> Result<()> {
        let mut packet = [0; 1024];
        let n = self.cadence.next_frames() * self.format.frame_bytes() as usize;
        let bytes = packet.get_mut(..n).ok_or(XhciError::Length)?;
        fill(bytes);
        c.submit_iso(&self.pipe, Some(bytes))
    }
    pub fn queue_input<S: Seam>(&self, c: &mut Controller<S>) -> Result<()> {
        c.submit_iso(&self.pipe, None)
    }
    pub fn reap<S: Seam>(
        &mut self,
        c: &mut Controller<S>,
        bytes: &mut [u8],
    ) -> Result<Option<usize>> {
        if let Some(fb) = &self.feedback {
            let mut data = [0; 1024];
            while let Some(done) = c.reap_iso(fb, &mut data)? {
                if matches!(done.code, 1 | 13) && done.actual != 0 {
                    self.cadence
                        .explicit(self.high_speed, &data[..done.actual])
                        .ok_or(XhciError::Unsupported)?;
                }
                c.submit_iso(fb, None)?;
            }
        }
        let Some(done) = c.reap_iso(&self.pipe, bytes)? else {
            return Ok(None);
        };
        self.underruns = done.underruns;
        match done.code {
            1 | 13 => self.completed += 1,
            23 => self.missed += 1,
            code => return Err(XhciError::Completion(code)),
        }
        if done.actual % self.format.frame_bytes() as usize != 0 {
            return Err(XhciError::Length);
        }
        Ok(Some(done.actual))
    }
    pub fn close<S: Seam>(self, c: &mut Controller<S>, claims: &mut Claims) -> Result<()> {
        c.select_device(self.claim.slot())?;
        c.close_iso(self.pipe)?;
        if let Some(fb) = self.feedback {
            c.close_iso(fb)?;
        }
        c.control_no_data(set_interface(self.claim.number(), 0).to_bytes())?;
        claims.release(self.claim);
        Ok(())
    }
}
