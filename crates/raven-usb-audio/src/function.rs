// SPDX-License-Identifier: BSD-3-Clause
//! Discover Type I PCM alternatives from USB core descriptors. Rates remain
//! local to one terminal/clock. Unsupported functions do not suppress HID.
use crate::PcmFormat;
use alloc::vec::Vec;
use raven_usb_core::{Configuration, EndpointDescriptor, Interface};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub min: u32,
    pub max: u32,
    pub step: u32,
}
impl Range {
    pub fn contains(self, rate: u32) -> bool {
        (self.min..=self.max).contains(&rate)
            && (self.step == 0 || (rate - self.min) % self.step == 0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Feature {
    pub unit: u8,
    pub mute: bool,
    pub volume: bool,
}

#[derive(Clone, Debug)]
pub struct Alternate {
    pub control: u8,
    pub interface: u8,
    pub alternate: u8,
    pub terminal: u8,
    pub endpoint: EndpointDescriptor,
    pub feedback: Option<EndpointDescriptor>,
    pub clock: Option<u8>,
    pub writable_rate: bool,
    pub feature: Option<Feature>,
    pub channels: u8,
    pub bytes: u8,
    pub bits: u8,
    pub rates: Vec<Range>,
    pub lock_ms: u16,
}

fn word(d: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(i..i + 2)?.try_into().ok()?))
}
fn triple(d: &[u8], i: usize) -> Option<u32> {
    Some(u32::from(word(d, i)?) | (u32::from(*d.get(i + 2)?) << 16))
}
fn field(d: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(i..i + 4)?.try_into().ok()?))
}
fn unique<'a>(mut records: impl Iterator<Item = &'a Vec<u8>>) -> Option<&'a [u8]> {
    let d = records.next()?;
    records.next().is_none().then_some(d)
}
fn desc(i: &Interface, kind: u8, sub: u8) -> Option<&[u8]> {
    unique(
        i.class_specific
            .iter()
            .filter(|d| d.get(1..3) == Some(&[kind, sub])),
    )
}
fn entity(i: &Interface, id: u8) -> Option<&[u8]> {
    if id == 0 {
        return None;
    }
    unique(
        i.class_specific
            .iter()
            .filter(|d| d[1] == 0x24 && d.get(2) != Some(&1) && d.get(3) == Some(&id)),
    )
}

fn feature(ac: &Interface, terminal: u8, capture: bool, v2: bool) -> Option<Feature> {
    let d = if capture {
        let output = entity(ac, terminal)?;
        entity(ac, *output.get(7)?)?
    } else {
        unique(
            ac.class_specific
                .iter()
                .filter(|d| d.get(1..3) == Some(&[0x24, 6]) && d.get(4) == Some(&terminal)),
        )?
    };
    if d.get(2) != Some(&6) || *d.get(3)? == 0 {
        return None;
    }
    let (mute, volume) = if v2 {
        let mask = field(d, 5)?;
        (mask & 3 == 3, mask & 12 == 12)
    } else {
        let sz = usize::from(*d.get(5)?);
        if sz == 0 || d.len() < 7 + sz {
            return None;
        }
        (d[6] & 1 != 0, d[6] & 2 != 0)
    };
    Some(Feature {
        unit: d[3],
        mute,
        volume,
    })
}

fn parse(c: &Configuration, ac: &Interface, s: &Interface) -> Option<Alternate> {
    let control = ac.descriptor.number;
    let interface = s.descriptor.number;
    let header = desc(ac, 0x24, 1)?;
    let v2 = match (
        word(header, 3)?,
        ac.descriptor.protocol,
        s.descriptor.protocol,
    ) {
        // UAC1 defines no AC protocol. Some implementations put a
        // nonzero reserved value here. Require a v1 header, explicit
        // streaming association and v1 AS protocol; never cross into v2/v3.
        (0x100, 0..=0x0f, 0) => {
            let count = usize::from(*header.get(7)?);
            if !header.get(8..8 + count)?.contains(&interface) {
                return None;
            }
            false
        }
        (0x200, 0x20, 0x20) => {
            let iad = c
                .associations
                .iter()
                .find(|d| d[2] == control && d[4] == 1 && d[6] == 0x20)?;
            if interface.checked_sub(control)? >= iad[3] {
                return None;
            }
            true
        }
        _ => return None,
    };
    let general = desc(s, 0x24, 1)?;
    let terminal = *general.get(3)?;
    let term = entity(ac, terminal)?;
    if word(term, 4)? != 0x101 {
        return None;
    }
    let fmt = desc(s, 0x24, 2)?;
    if fmt.get(3) != Some(&1) {
        return None;
    }
    // Direction follows the streaming terminal. Legacy nine-byte UAC1
    // endpoints may use bSynchAddress alone to identify feedback.
    let capture = match term[2] {
        2 => false,
        3 => true,
        _ => return None,
    };
    let mut data = s.endpoints.iter().filter(|e| {
        (e.address.to_byte() & 128 != 0) == capture
            && e.attributes & 3 == 1
            && matches!((e.attributes >> 4) & 3, 0 | 2)
    });
    let endpoint = *data.next()?;
    if endpoint.additional != 0 || endpoint.max_packet_size > 1024 || data.next().is_some() {
        return None;
    }
    let mut others = s.endpoints.iter().filter(|e| e.address != endpoint.address);
    let feedback = match others.next() {
        None => None,
        Some(e)
            if !capture
                && others.next().is_none()
                && e.attributes & 3 == 1
                && e.address.to_byte() & 128 != 0
                && e.additional == 0
                && matches!(e.max_packet_size, 3 | 4)
                && match endpoint.sync_address {
                    Some(0) | None => e.attributes & 0x30 == 0x10,
                    Some(addr) => {
                        addr == e.address.to_byte() && matches!(e.attributes & 0x30, 0 | 0x10)
                    }
                } =>
        {
            Some(*e)
        }
        _ => return None,
    };
    let ep = desc(s, 0x25, 1);
    let mut rates = Vec::new();
    let (channels, bytes, bits, clock, writable_rate) = if !v2 {
        if word(general, 5)? != 1 {
            return None;
        }
        let n = usize::from(*fmt.get(7)?);
        if n == 0 {
            let min = triple(fmt, 8)?;
            let max = triple(fmt, 11)?;
            if min == 0 || min > max {
                return None;
            }
            rates.push(Range { min, max, step: 1 });
        } else {
            for i in 0..n {
                let hz = triple(fmt, 8 + i * 3)?;
                if hz == 0 {
                    return None;
                }
                rates.push(Range {
                    min: hz,
                    max: hz,
                    step: 0,
                });
            }
        }
        (
            fmt[4],
            fmt[5],
            fmt[6],
            None,
            ep.and_then(|d| d.get(3)).is_some_and(|b| b & 1 != 0),
        )
    } else {
        if *general.get(5)? != 1 || field(general, 6)? & 1 == 0 {
            return None;
        }
        let clock = *term.get(if capture { 8 } else { 7 })?;
        let src = entity(ac, clock)?;
        if src[2] != 10 || *src.get(5)? & 1 == 0 {
            return None;
        }
        (
            *general.get(10)?,
            *fmt.get(4)?,
            *fmt.get(5)?,
            Some(clock),
            src[5] & 3 == 3,
        )
    };
    if !matches!(channels, 1 | 2) || !matches!((bytes, bits), (2, 16) | (3, 24) | (4, 24 | 32)) {
        return None;
    }
    let lock_ms = ep
        .and_then(|d| {
            let at = if v2 { 5 } else { 4 };
            (*d.get(at)? == 1).then(|| word(d, at + 1)).flatten()
        })
        .unwrap_or(0);
    Some(Alternate {
        control,
        interface,
        alternate: s.descriptor.alternate,
        terminal,
        endpoint,
        feedback,
        clock,
        writable_rate,
        feature: feature(ac, terminal, capture, v2),
        channels,
        bytes,
        bits,
        rates,
        lock_ms,
    })
}

pub fn discover(c: &Configuration) -> Vec<Alternate> {
    let mut found = Vec::new();
    for s in &c.interfaces {
        let d = s.descriptor;
        if (d.class, d.subclass) != (1, 2) || d.alternate == 0 || c.interface(d.number, 0).is_none()
        {
            continue;
        }
        let mut candidates = c
            .interfaces
            .iter()
            .filter(|a| {
                let d = a.descriptor;
                (d.class, d.subclass, d.alternate) == (1, 1, 0)
            })
            .filter_map(|a| parse(c, a, s));
        if let Some(alt) = candidates.next()
            && candidates.next().is_none()
        {
            found.push(alt);
        }
    }
    found
}

impl Alternate {
    /// Match an implicit feedback source by an explicit UAC1 reference
    /// or the UAC2 feedback usage and common clock. A microphone on the
    /// same device alone is insufficient evidence of a shared clock.
    pub fn implicit_source(&self, source: &Self) -> bool {
        if self.capture()
            || !source.capture()
            || self.control != source.control
            || self.interface == source.interface
            || self.feedback.is_some()
            || self.endpoint.attributes & 12 != 4
            || source.endpoint.attributes & 12 != 4
        {
            return false;
        }
        match (self.clock, source.clock) {
            (None, None) => self.endpoint.sync_address == Some(source.endpoint.address.to_byte()),
            (Some(a), Some(b)) => a == b && source.endpoint.attributes & 0x30 == 0x20,
            _ => false,
        }
    }
    pub fn capture(&self) -> bool {
        self.endpoint.address.to_byte() & 128 != 0
    }

    /// Validate exact UAC2 RANGE payload; never expand untrusted ranges.
    pub fn clock_ranges(&mut self, bytes: &[u8]) -> Option<()> {
        self.clock?;
        let n = usize::from(word(bytes, 0)?);
        if !(1..=128).contains(&n) || bytes.len() != 2 + n * 12 {
            return None;
        }
        let mut rates = Vec::with_capacity(n);
        for d in bytes[2..].chunks_exact(12) {
            let (min, max, step) = (field(d, 0)?, field(d, 4)?, field(d, 8)?);
            if min == 0 || min > max || (step == 0 && min != max) {
                return None;
            }
            rates.push(Range { min, max, step });
        }
        self.rates = rates;
        Some(())
    }

    pub fn negotiate(&self, hz: u32, microframes: u32) -> Option<PcmFormat> {
        if !self.rates.iter().any(|r| r.contains(hz)) || !microframes.is_power_of_two() {
            return None;
        }
        let fmt = PcmFormat {
            channels: self.channels,
            subframe_bytes: self.bytes,
            bit_resolution: self.bits,
            rate_hz: hz,
        };
        fmt.validate().ok()?;
        let frames = (u64::from(hz) * u64::from(microframes)).div_ceil(8000);
        (frames * u64::from(fmt.frame_bytes()) <= u64::from(self.endpoint.max_packet_size))
            .then_some(fmt)
    }
}
