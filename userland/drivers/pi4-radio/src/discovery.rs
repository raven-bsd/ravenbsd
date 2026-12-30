// SPDX-License-Identifier: BSD-3-Clause
//! Short-lived diagnostic discovery policy. No pairing or trust decisions.
use alloc::{string::String, vec::Vec};
use core::fmt::Write;
use raven_pi4::bluetooth::{Error, le_reports};

/// Address namespaces are deliberately distinct even for equal addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// BR/EDR inquiry.
    Classic,
    /// LE public address.
    Public,
    /// LE random address.
    Random,
}

/// Keep advertising and scan response data separate. Render untrusted
/// text only on demand; never send terminal control bytes to the CLI.
pub struct Device {
    /// Controller byte order.
    pub address: [u8; 6],
    /// Transport and address type.
    pub kind: Kind,
    /// Last available signal strength in dBm.
    pub rssi: Option<i8>,
    /// BR/EDR class of device.
    pub class: Option<u32>,
    /// Observations this scan.
    pub reports: u32,
    /// Page scan repetition mode for remote name requests.
    pub repetition: u8,
    /// Clock offset with the valid bit set.
    pub clock: [u8; 2],
    ad: [u8; 240],
    response: [u8; 31],
    name: [u8; 248],
    complete: bool,
}
impl Device {
    fn new(kind: Kind, address: [u8; 6]) -> Self {
        Self {
            address,
            kind,
            rssi: None,
            class: None,
            reports: 0,
            repetition: 0,
            clock: [0; 2],
            ad: [0; 240],
            response: [0; 31],
            name: [0; 248],
            complete: false,
        }
    }
    fn set_name(&mut self, bytes: &[u8], complete: bool) {
        if bytes.is_empty() || bytes[0] == 0 || (!complete && self.complete) {
            return;
        }
        self.name.fill(0);
        let n = bytes.len().min(self.name.len());
        self.name[..n].copy_from_slice(&bytes[..n]);
        self.complete = complete;
    }
    fn data(&mut self, bytes: &[u8], response: bool) {
        let dst: &mut [u8] = if response {
            &mut self.response
        } else {
            &mut self.ad
        };
        dst.fill(0);
        dst[..bytes.len()].copy_from_slice(bytes);
        fields(bytes, |tag, v| {
            if matches!(tag, 8 | 9) {
                self.set_name(v, tag == 9)
            }
        });
    }
    /// Whether a remote name request could add information.
    pub fn needs_name(&self) -> bool {
        self.kind == Kind::Classic && !self.complete
    }
    /// Append one CLI record.
    pub fn render(&self, out: &mut String) {
        let _ = write!(out, "{:?} ", self.kind);
        for (i, b) in self.address.iter().rev().enumerate() {
            if i > 0 {
                out.push(':')
            }
            let _ = write!(out, "{b:02X}");
        }
        if let Some(db) = self.rssi {
            let _ = write!(out, " {db} dBm");
        }
        if let Some(c) = self.class {
            let _ = write!(out, " class={c:06x}");
        }
        let _ = write!(out, " reports={} ", self.reports);
        let name = self.name.split(|b| *b == 0).next().unwrap_or_default();
        for ch in String::from_utf8_lossy(name)
            .chars()
            .filter(|c| !c.is_control())
        {
            out.push(ch)
        }
        for data in [&self.ad[..], &self.response[..]] {
            fields(data, |tag, v| {
                let width = match tag {
                    2 | 3 => 2,
                    4 | 5 => 4,
                    6 | 7 => 16,
                    255 => {
                        out.push_str(" manufacturer=");
                        for b in v {
                            let _ = write!(out, "{b:02x}");
                        }
                        return;
                    }
                    _ => return,
                };
                for id in v.chunks_exact(width) {
                    out.push_str(" uuid=");
                    for b in id.iter().rev() {
                        let _ = write!(out, "{b:02x}");
                    }
                }
            });
        }
        out.push('\n');
    }
}
fn fields(mut data: &[u8], mut f: impl FnMut(u8, &[u8])) {
    while let Some((&n, rest)) = data.split_first() {
        let Some((field, next)) = rest.split_at_checked(n.into()) else {
            break;
        };
        let Some((&tag, v)) = field.split_first() else {
            break;
        };
        f(tag, v);
        data = next;
    }
}

/// Bounded cache for a single discovery run.
pub struct Devices {
    /// Unique devices in order of observation.
    pub entries: Vec<Device>,
    /// Reports refused at capacity.
    pub dropped: u64,
}
impl Default for Devices {
    fn default() -> Self {
        Self {
            entries: Vec::with_capacity(128),
            dropped: 0,
        }
    }
}
impl Devices {
    fn update(&mut self, kind: Kind, address: [u8; 6], rssi: Option<i8>) -> Option<&mut Device> {
        let i = self
            .entries
            .iter()
            .position(|d| d.kind == kind && d.address == address)
            .unwrap_or(self.entries.len());
        if i == self.entries.len() {
            if i >= self.entries.capacity() {
                self.dropped += 1;
                return None;
            }
            self.entries.push(Device::new(kind, address));
        }
        let dev = &mut self.entries[i];
        dev.reports = dev.reports.saturating_add(1);
        if let Some(db) = rssi
            && db != 127
        {
            dev.rssi = Some(db)
        }
        Some(dev)
    }
    /// Consume an H4 event, ignoring unrelated events.
    pub fn event(&mut self, frame: &[u8]) -> Result<(), Error> {
        let [4, code, n, data @ ..] = frame else {
            return Err(Error::Completion);
        };
        if usize::from(*n) != data.len() {
            return Err(Error::Completion);
        }
        match *code {
            0x3e if data.first() == Some(&2) => le_reports(frame, |a| {
                let kind = if a.random { Kind::Random } else { Kind::Public };
                if let Some(d) = self.update(kind, a.address, Some(a.rssi)) {
                    d.data(a.data, a.kind == 4);
                }
            })?,
            2 | 0x22 | 0x2f => {
                let [count, records @ ..] = data else {
                    return Err(Error::Completion);
                };
                let size = match *code {
                    0x2f if *count == 1 => 254,
                    0x2f => return Err(Error::Completion),
                    0x22 if records.len() == usize::from(*count) * 15 => 15,
                    _ => 14,
                };
                if *count == 0 || records.len() != size * usize::from(*count) {
                    return Err(Error::Completion);
                }
                for r in records.chunks_exact(size) {
                    let class = if *code == 2 || size == 15 { 9 } else { 8 };
                    let db = (*code != 2).then(|| r[class + 5] as i8);
                    if let Some(d) = self.update(Kind::Classic, r[..6].try_into().unwrap(), db) {
                        d.repetition = r[6];
                        d.clock = [r[class + 3], r[class + 4] | 0x80];
                        d.class = Some(u32::from_le_bytes([
                            r[class],
                            r[class + 1],
                            r[class + 2],
                            0,
                        ]));
                        if size == 254 {
                            d.data(&r[14..], false);
                        }
                    }
                }
            }
            7 if data.len() == 255 && data[0] == 0 => {
                if let Some(d) = self
                    .entries
                    .iter_mut()
                    .find(|d| d.kind == Kind::Classic && d.address == data[1..7])
                {
                    d.set_name(&data[7..], true);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// One diagnostic operation at a time. Cancellation sends the matching HCI
/// command and waits for completion before any new operation can start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scan {
    /// General inquiry.
    Classic,
    /// Listen for LE advertisements.
    Passive,
    /// Request LE scan responses too.
    Active,
}
impl Scan {
    /// Inquiry or LE scan parameters (follow with scan enable).
    pub fn start(self) -> &'static [u8] {
        match self {
            Self::Classic => &[1, 1, 4, 5, 0x33, 0x8b, 0x9e, 6, 0],
            Self::Active => &[1, 11, 32, 7, 1, 0x60, 0, 0x30, 0, 0, 0],
            Self::Passive => &[1, 11, 32, 7, 0, 0x60, 0, 0x30, 0, 0, 0],
        }
    }
    /// Inquiry cancel or LE scan disable.
    pub fn cancel(self) -> &'static [u8] {
        match self {
            Self::Classic => &[1, 2, 4, 0],
            _ => &[1, 12, 32, 2, 0, 0],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn merged_response_and_untrusted_fields() {
        let mut d = Devices::default();
        let frame = [
            4, 62, 16, 2, 1, 0, 1, 1, 2, 3, 4, 5, 6, 4, 3, 3, 0x0d, 0x18, 210,
        ];
        d.event(&frame).unwrap();
        d.event(&frame).unwrap();
        d.event(&[
            4, 62, 21, 2, 1, 4, 1, 1, 2, 3, 4, 5, 6, 9, 4, 9, b'A', 27, b'B', 3, 255, 1, 2, 211,
        ])
        .unwrap();
        let mut text = String::new();
        d.entries[0].render(&mut text);
        assert!(
            text.contains("reports=3 AB uuid=180d manufacturer=0102"),
            "{text}"
        );
        assert_eq!(d.entries.len(), 1);
        assert!(d.event(&frame[..18]).is_err());
    }
    #[test]
    fn inquiry_and_extended_name() {
        let mut d = Devices::default();
        d.event(&[4, 2, 15, 1, 1, 2, 3, 4, 5, 6, 1, 0, 0, 1, 2, 3, 0, 0])
            .unwrap();
        assert_eq!(d.entries[0].class, Some(0x030201));
        assert!(d.entries[0].needs_name());
        let mut e = [0; 258];
        e[..22].copy_from_slice(&[
            4, 47, 255, 1, 1, 2, 3, 4, 5, 6, 1, 0, 1, 2, 3, 0, 0, 220, 3, 9, b'B', b'T',
        ]);
        d.event(&e).unwrap();
        assert_eq!(d.entries[0].rssi, Some(-36));
        assert!(!d.entries[0].needs_name());
        e[3] = 2;
        assert!(d.event(&e).is_err());
    }
}
