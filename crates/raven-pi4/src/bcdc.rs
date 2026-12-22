// SPDX-License-Identifier: ISC
// Copyright (c) 2010-2016 Broadcom Corporation
// Copyright (c) 2016,2017 Patrick Wildt <patrick@blueri.se>
//
// Permission to use, copy, modify, and/or distribute this software for any
// purpose with or without fee is hereby granted, provided that the above
// copyright notice and this permission notice appear in all copies.
//
// THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
// WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
// MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
// ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
// WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
// ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
// OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
//! Single-station BCDC v2. Command and event formats from NetBSD
//! sys/dev/ic/bwfm.c and bwfmreg.h, revision 36eddebcc36c.
use crate::sdio::{Error, Sdpcm};

/// One outstanding control operation on interface zero. On transport
/// timeout reset the transport before reusing the request sequence.
#[derive(Default)]
pub struct Control {
    next: u16,
    pending: Option<(u32, u32, usize)>,
}

impl Control {
    /// Encode a zero-initialized GET_VAR including space for the result.
    pub fn get<'a>(
        &mut self,
        name: &str,
        size: usize,
        out: &'a mut [u8],
    ) -> Result<&'a mut [u8], Error> {
        self.request(name, false, size, out)
    }
    /// Encode SET_VAR. Only a trusted driver should choose variable names.
    pub fn set<'a>(
        &mut self,
        name: &str,
        value: &[u8],
        out: &'a mut [u8],
    ) -> Result<&'a mut [u8], Error> {
        let frame = self.request(name, true, value.len(), out)?;
        frame[17 + name.len()..].copy_from_slice(value);
        Ok(frame)
    }
    fn request<'a>(
        &mut self,
        name: &str,
        set: bool,
        size: usize,
        out: &'a mut [u8],
    ) -> Result<&'a mut [u8], Error> {
        if self.pending.is_some() || name.is_empty() || name.as_bytes().contains(&0) {
            return Err(Error::Protocol);
        }
        let len = size
            .checked_add(name.len() + 1)
            .filter(|n| *n <= 8192)
            .ok_or(Error::Range)?;
        let buf = out.get_mut(..16 + len).ok_or(Error::Range)?;
        let set = u32::from(set);
        let cmd = 262 + set;
        let flags = (u32::from(self.next) << 16) | (set << 1);
        buf.fill(0);
        buf[..4].copy_from_slice(&cmd.to_le_bytes());
        buf[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        buf[8..12].copy_from_slice(&flags.to_le_bytes());
        buf[16..16 + name.len()].copy_from_slice(name.as_bytes());
        self.pending = Some((cmd, flags, len));
        self.next = self.next.wrapping_add(1);
        Ok(buf)
    }
    /// Consume only the matching DCMD. Ignore stale replies without
    /// completing the current request. Never expose transfer padding.
    pub fn complete<'a>(&mut self, frame: &'a [u8]) -> Result<&'a [u8], Error> {
        let (cmd, flags, max) = self.pending.ok_or(Error::Protocol)?;
        let (hdr, data) = frame.split_at_checked(16).ok_or(Error::Protocol)?;
        let word = |i: usize| u32::from_le_bytes([hdr[i], hdr[i + 1], hdr[i + 2], hdr[i + 3]]);
        if word(0) != cmd || word(8) & !1 != flags {
            return Err(Error::Protocol);
        }
        if word(8) & 1 != 0 || word(12) != 0 {
            self.pending = None;
            return Err(Error::Firmware);
        }
        let len = word(4) as usize;
        if len > max {
            return Err(Error::Protocol);
        }
        let result = data.get(..len).ok_or(Error::Protocol)?;
        self.pending = None;
        Ok(result)
    }

    /// Send a previously authenticated country locale matrix to firmware.
    /// NetBSD bwfm_process_blob / bwfm_dload_data. The trusted caller checks
    /// board and firmware compatibility and enforces a single deadline across
    /// all exchanges. A partial failure requires device recovery before use.
    /// `exchange` sends the first `n` bytes and replaces them with a BCDC
    /// control reply. Success here does not select or authorize a country.
    pub fn load_clm(
        &mut self,
        blob: &[u8],
        scratch: &mut [u8],
        mut exchange: impl FnMut(&mut [u8], usize) -> Result<usize, Error>,
    ) -> Result<(), Error> {
        const MAX: usize = 1400;
        const NAME: &str = "clmload";
        const VERSION: u16 = 1 << 12;
        const BEGIN: u16 = 1 << 1;
        const END: u16 = 1 << 2;
        if blob.is_empty() {
            return Err(Error::Firmware);
        }
        let mut chunks = blob.chunks(MAX);
        let mut flags = VERSION | BEGIN;
        while let Some(chunk) = chunks.next() {
            if chunks.len() == 0 {
                flags |= END;
            }
            let frame = self.request(NAME, true, 12 + chunk.len(), scratch)?;
            let value = &mut frame[17 + NAME.len()..];
            value[..2].copy_from_slice(&flags.to_le_bytes());
            value[2..4].copy_from_slice(&2u16.to_le_bytes()); // DLOAD_TYPE_CLM
            value[4..8].copy_from_slice(&(chunk.len() as u32).to_le_bytes());
            // request() already zeroed the CRC at offset 8.
            value[12..].copy_from_slice(chunk);
            let n = frame.len();
            let received = exchange(scratch, n)?;
            self.complete(scratch.get(..received).ok_or(Error::Range)?)?;
            flags = VERSION;
        }
        Ok(())
    }
}

/// Identifies one association, including a reconnect to the same AP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Association {
    generation: u64,
    /// Access point address in the firmware event.
    pub bssid: [u8; 6],
}

/// Events and EAPOL are private to the driver and supplicant.
#[derive(Debug, PartialEq, Eq)]
pub enum Frame<'a> {
    /// Ordinary authenticated frame for the shared ring.
    Ethernet(&'a [u8]),
    /// Key management frame, never posted on the shared ring.
    Eapol(&'a [u8]),
    /// A link indication starts a fresh handshake.
    Associated(Association),
    /// Revoke the controlled port and remove the keys.
    Disconnected,
    /// Unrelated controller event.
    Other,
}

/// Controlled port for a trusted WPA2/CCMP supplicant.
#[derive(Default)]
pub struct Station {
    generation: u64,
    current: Option<Association>,
    authorized: bool,
}

impl Station {
    /// Current link identity, including a new generation on reassociation.
    pub fn association(&self) -> Option<Association> {
        self.current
    }

    /// The controlled port is open for ordinary Ethernet traffic.
    pub fn authorized(&self) -> bool {
        self.authorized
    }

    /// Called only by the supplicant after verifying the peer and
    /// successfully installing both pairwise and group keys.
    pub fn keys_installed(&mut self, association: Association) -> Result<(), Error> {
        if self.current != Some(association) {
            return Err(Error::Protocol);
        }
        self.authorized = true;
        Ok(())
    }
    /// Close immediately on key removal, timeout, reset or transport loss.
    pub fn disconnect(&mut self) {
        self.authorized = false;
        self.current = None;
    }
    /// Decode SDPCM event and data channels, including optional BCDC metadata.
    pub fn receive<'a>(&mut self, channel: u8, packet: &'a [u8]) -> Result<Frame<'a>, Error> {
        let [version, _, iface, offset, rest @ ..] = packet else {
            return Err(Error::Protocol);
        };
        if version >> 4 != 2 || iface & 15 != 0 {
            return Err(Error::Protocol);
        }
        let data = rest
            .get(usize::from(*offset) * 4..)
            .ok_or(Error::Protocol)?;
        let ethertype = data.get(12..14).ok_or(Error::Protocol)?;
        match (channel, ethertype) {
            (1, [0x88, 0x6c]) => self.event(data),
            (2, [0x88, 0x6c]) => Err(Error::Protocol),
            (2, [0x88, 0x8e]) if self.current.is_some() && data.len() <= 1514 => {
                Ok(Frame::Eapol(data))
            }
            (2, _) if self.authorized && data.len() <= 1514 => Ok(Frame::Ethernet(data)),
            _ => Err(Error::Protocol),
        }
    }
    fn event(&mut self, frame: &[u8]) -> Result<Frame<'static>, Error> {
        let (header, body) = frame.split_at_checked(72).ok_or(Error::Protocol)?;
        if header[19..24] != [0, 16, 24, 0, 1] || header[70..] != [0, 0] {
            return Err(Error::Protocol);
        }
        let word =
            |i: usize| u32::from_be_bytes([header[i], header[i + 1], header[i + 2], header[i + 3]]);
        if word(44) as usize > body.len() {
            return Err(Error::Protocol);
        }
        match word(28) {
            16 if header[27] & 1 != 0 && word(32) == 0 && word(36) == 0 => {
                self.disconnect();
                let bssid = header[48..54].try_into().map_err(|_| Error::Protocol)?;
                if header[48] & 1 != 0 || bssid == [0; 6] {
                    return Err(Error::Protocol);
                }
                self.generation = self.generation.checked_add(1).ok_or(Error::Range)?;
                let association = Association {
                    generation: self.generation,
                    bssid,
                };
                self.current = Some(association);
                Ok(Frame::Associated(association))
            }
            5 | 6 | 11 | 12 | 16 => {
                self.disconnect();
                Ok(Frame::Disconnected)
            }
            _ => Ok(Frame::Other),
        }
    }
    /// Private supplicant path for EAPOL to the current AP. Never accept
    /// a delayed handshake response from a previous association.
    pub fn send_eapol(
        &self,
        association: Association,
        bus: &mut Sdpcm,
        frame: &[u8],
        scratch: &mut [u8],
        write: impl FnOnce(&[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.current != Some(association)
            || !(18..=1514).contains(&frame.len())
            || frame[..6] != association.bssid
            || !matches!(&frame[12..16], [0x88, 0x8e, 1..=3, 0..=3])
            || usize::from(u16::from_be_bytes([frame[16], frame[17]])) != frame.len() - 18
        {
            return Err(Error::Protocol);
        }
        bus.send(2, &[0x20, 0, 0, 0], frame, scratch, write)
    }

    /// Send an ordinary frame from the ring. Management and key traffic
    /// cannot originate there, even after the port has opened.
    pub fn transmit(
        &self,
        bus: &mut Sdpcm,
        frame: &[u8],
        scratch: &mut [u8],
        write: impl FnOnce(&[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if !self.authorized
            || !(14..=1514).contains(&frame.len())
            || matches!(&frame[12..14], [0x88, 0x6c | 0x8e])
        {
            return Err(Error::Protocol);
        }
        bus.send(2, &[0x20, 0, 0, 0], frame, scratch, write)
    }
}
