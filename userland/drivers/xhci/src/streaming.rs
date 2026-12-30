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

fn string_payload(bytes: &[u8]) -> Option<&[u8]> {
    let &[length, 3, ..] = bytes else { return None };
    if length < 4 || length % 2 != 0 {
        return None;
    }
    bytes.get(2..usize::from(length))
}

fn decode_name(bytes: &[u8]) -> Option<alloc::string::String> {
    let units = string_payload(bytes)?
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]));
    let mut name = alloc::string::String::new();
    for ch in char::decode_utf16(units) {
        let ch = ch.ok()?;
        if ch.is_control() || matches!(ch,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {
            continue;
        }
        if name.len() + ch.len_utf8() > 96 {
            break;
        }
        name.push(ch);
    }
    (!name.trim().is_empty()).then(|| name.trim().into())
}

/// Read product and manufacturer in an advertised language at attachment.
pub fn product_name<S: Seam>(
    c: &mut Controller<S>,
    device: &raven_usb_core::DeviceDescriptor,
) -> Option<alloc::string::String> {
    let mut fetch = |index: u8, lang: u16| {
        let mut bytes = [0; 255];
        let [lo, hi] = lang.to_le_bytes();
        let n = c
            .control(
                [0x80, 6, index, 3, lo, hi, 255, 0],
                &mut bytes,
                ControlDirection::In,
            )
            .ok()?;
        bytes.get_mut(n..)?.fill(0);
        (usize::from(bytes[0]) <= n).then_some(bytes)
    };
    let langs = fetch(0, 0)?;
    let bytes = string_payload(&langs)?;
    let lang = u16::from_le_bytes([bytes[0], bytes[1]]);
    let mut text = |i| {
        if i == 0 {
            None
        } else {
            decode_name(&fetch(i, lang)?)
        }
    };
    let product = text(device.product);
    let maker = text(device.manufacturer);
    match (maker, product) {
        (Some(m), Some(p)) if !p.to_ascii_lowercase().starts_with(&m.to_ascii_lowercase()) => {
            let full = alloc::format!("{m} {p}");
            Some(if full.len() <= 96 { full } else { p })
        }
        (_, Some(p)) => Some(p),
        (m, None) => m,
    }
}

#[test]
fn product_text_is_bounded_and_terminal_safe() {
    assert_eq!(
        decode_name(&[10, 3, 27, 0, 65, 0, 13, 0, 0xa9, 3]).as_deref(),
        Some("AΩ")
    );
    assert_eq!(decode_name(&[4, 3, 0, 0xd8]), None);
    assert_eq!(decode_name(&[8, 3, 65, 0]), None);
}

pub struct Stream {
    implicit: Option<Implicit>,
    domain: Option<(u8, u8)>,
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
struct Implicit {
    source: alloc::boxed::Box<Stream>,
    period: u32,
    elapsed: u32,
    frames: u32,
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
    let claim = claims.claim(slot, alt.interface).ok_or(XhciError::Access)?;
    let setup = || set_interface(alt.interface, alt.alternate).to_bytes();
    let mut handles = alloc::vec::Vec::new();
    let mut implicit = None;
    let result = (|| {
        if !alt.capture() && ep.attributes & 12 == 4 && alt.feedback.is_none() {
            let cfg = claims.configuration(slot).ok_or(XhciError::Access)?;
            let mut matching = None;
            for mut source in raven_usb_audio::function::discover(cfg)
                .into_iter()
                .filter(|s| alt.implicit_source(s))
            {
                let period = interval(c.speed(), source.endpoint.interval)?;
                read_rates(c, &mut source)?;
                if source.negotiate(hz, period).is_none() {
                    continue;
                }
                if matching.is_some() {
                    return Err(XhciError::Unsupported);
                }
                matching = Some((source, period));
            }
            let (source, period) = matching.ok_or(XhciError::Unsupported)?;
            let source = alloc::boxed::Box::new(open(c, claims, slot, &source, hz)?);
            let sync = implicit.insert(Implicit {
                source,
                period,
                elapsed: 0,
                frames: 0,
            });
            for _ in 0..24 {
                sync.source.queue_input(c)?;
            }
        }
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
        if let Some(sync) = implicit {
            let _ = sync.source.close(c, claims);
        }
        for h in handles {
            let _ = c.close_iso(h);
        }
        let _ = c.control_no_data(set_interface(alt.interface, 0).to_bytes());
        claims.release(claim);
        return Err(e);
    }
    let pipe = handles.remove(0);
    Ok(Stream {
        implicit,
        domain: alt.clock.map(|clock| (alt.control, clock)),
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
    /// A shared UAC2 clock cannot be retuned underneath an active stream.
    pub fn shares_clock(&self, slot: u8, other: &Alternate) -> bool {
        self.claim.slot() == slot
            && self.domain.is_some()
            && self.domain == other.clock.map(|id| (other.control, id))
    }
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
        if let Some(sync) = self.implicit.as_mut() {
            let mut buf = [0; 1024];
            while let Some(n) = sync.source.reap(c, &mut buf)? {
                sync.source.queue_input(c)?;
                if n == 0 {
                    sync.frames = 0;
                    sync.elapsed = 0;
                    continue;
                }
                sync.frames += n as u32 / sync.source.format.frame_bytes();
                sync.elapsed += sync.period;
                // Average quantized IN packet lengths across at least 16 ms.
                if sync.elapsed >= 128 {
                    self.cadence
                        .implicit(sync.frames, sync.elapsed)
                        .ok_or(XhciError::Unsupported)?;
                    sync.elapsed = 0;
                    sync.frames = 0;
                }
            }
        }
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
        if let Some(sync) = self.implicit {
            sync.source.close(c, claims)?;
        }
        Ok(())
    }
}
