// SPDX-License-Identifier: BSD-3-Clause
//! Broadcom bootstrap over H4. Sequence and settling delays follow NetBSD
//! usr.sbin/btattach/init_bcm43xx.c. Keep the bootstrap baud rate throughout.
use crate::radio::{H4, Hcd};
#[cfg(any(test, feature = "bt-hid"))]
use raven_usb_hid::{BootReport, KeyEvents, Keyboard};

/// One operator-approved Classic keyboard. Link keys stay with the trusted
/// pairing service. Each new connection needs its own positive verification.
#[cfg(any(test, feature = "bt-hid"))]
#[derive(Default)]
pub struct KeyboardBond {
    approved: Option<[u8; 6]>,
    channel: Option<ClassicKeyboard>,
}

#[cfg(any(test, feature = "bt-hid"))]
impl KeyboardBond {
    /// Record explicit approval, in HCI address byte order. Forget the old
    /// device before accepting another keyboard.
    pub fn approve(&mut self, address: [u8; 6]) -> Result<(), Error> {
        if self.approved.is_some() || address == [0; 6] || address == [255; 6] {
            return Err(Error::Identity);
        }
        self.approved = Some(address);
        Ok(())
    }

    /// Match an ACL Connection Complete to the approved peer and the
    /// negotiated HID interrupt channel. SCO/eSCO cannot carry HID.
    pub fn connect(&mut self, event: &[u8], cid: u16) -> Result<(), Error> {
        let [4, 3, 11, 0, lo, hi, rest @ ..] = event else {
            return Err(Error::Completion);
        };
        if self.channel.is_some()
            || !matches!(rest, [_, _, _, _, _, _, 1, 0 | 1])
            || self.approved.as_ref().map(|a| a.as_slice()) != Some(&rest[..6])
        {
            return Err(Error::Identity);
        }
        self.channel = Some(ClassicKeyboard::new(u16::from_le_bytes([*lo, *hi]), cid)?);
        Ok(())
    }

    /// Pairing-service confirmation that this encrypted connection used
    /// the approved stored link key. An address match alone grants no input.
    pub fn verified(&mut self, address: [u8; 6], handle: u16) -> Result<(), Error> {
        let channel = self.channel.as_mut().ok_or(Error::Identity)?;
        if self.approved != Some(address) || channel.handle != handle {
            return Err(Error::Identity);
        }
        channel.verify_bond()
    }

    /// Pass through link security changes and release the disconnected CID.
    pub fn event(&mut self, event: &[u8]) -> Result<KeyEvents, Error> {
        let channel = self.channel.as_mut().ok_or(Error::Identity)?;
        let keys = channel.event(event)?;
        if channel.closed {
            self.channel = None;
        }
        Ok(keys)
    }

    /// Decode an ACL report only on the current verified connection.
    pub fn input(&mut self, packet: &[u8]) -> Result<KeyEvents, Error> {
        self.channel.as_mut().ok_or(Error::Identity)?.input(packet)
    }

    /// Either L2CAP channel closed. Retain the ACL for its final HCI events.
    pub fn release_input(&mut self) -> KeyEvents {
        let Some(channel) = self.channel.as_mut() else {
            return KeyEvents::default();
        };
        channel.bonded = false;
        channel.keys.update(&BootReport::default())
    }

    /// Revoke approval before returning any held-key releases.
    pub fn forget(&mut self) -> KeyEvents {
        self.approved = None;
        self.channel
            .take()
            .map_or_else(KeyEvents::default, |mut keys| keys.close())
    }
}

/// Decode one complete controller-to-host unicast BR/EDR ACL frame.
/// Check both length fields before dispatching signalling or HID data.
#[cfg(any(test, feature = "bt-hid"))]
pub fn acl_payload(handle: u16, packet: &[u8]) -> Result<(u16, &[u8]), Error> {
    let [2, lo, hi, a, b, c, d, e, f, body @ ..] = packet else {
        return Err(Error::Completion);
    };
    if handle > 0xeff
        || u16::from_le_bytes([*lo, *hi]) != handle | 0x2000
        || usize::from(u16::from_le_bytes([*a, *b])) != body.len() + 4
        || usize::from(u16::from_le_bytes([*c, *d])) != body.len()
    {
        return Err(Error::Completion);
    }
    Ok((u16::from_le_bytes([*e, *f]), body))
}

/// One negotiated Classic HID interrupt channel in boot protocol. The
/// connection owner supplies the local L2CAP CID, verifies the stored bond
/// and routes all authentication, encryption and disconnect events here.
#[cfg(any(test, feature = "bt-hid"))]
pub struct ClassicKeyboard {
    handle: u16,
    cid: u16,
    authenticated: bool,
    encrypted: bool,
    bonded: bool,
    closed: bool,
    keys: Keyboard,
}

#[cfg(any(test, feature = "bt-hid"))]
impl ClassicKeyboard {
    /// Begin with no input authority. Exclude reserved handles and fixed CIDs.
    pub fn new(handle: u16, cid: u16) -> Result<Self, Error> {
        if handle > 0xeff || cid < 0x40 {
            return Err(Error::Identity);
        }
        Ok(Self {
            handle,
            cid,
            authenticated: false,
            encrypted: false,
            bonded: false,
            closed: false,
            keys: Keyboard::new(),
        })
    }

    /// Called only after the trusted pairing service matches the authenticated
    /// connection to an approved keyboard bond.
    pub fn verify_bond(&mut self) -> Result<(), Error> {
        if self.closed || !self.authenticated || !self.encrypted {
            return Err(Error::Identity);
        }
        self.bonded = true;
        Ok(())
    }

    /// Close the input channel, releasing held keys on transport loss or unpair.
    pub fn close(&mut self) -> KeyEvents {
        self.closed = true;
        self.bonded = false;
        self.keys.update(&BootReport::default())
    }

    /// Process HCI Authentication Complete, Encryption Change or Disconnection
    /// Complete. Losing protection requires fresh authentication and approval.
    pub fn event(&mut self, event: &[u8]) -> Result<KeyEvents, Error> {
        let [4, kind, len, status, lo, hi, rest @ ..] = event else {
            return Err(Error::Completion);
        };
        if self.closed || self.handle != u16::from_le_bytes([*lo, *hi]) {
            return Err(Error::Identity);
        }
        if usize::from(*len) != 3 + rest.len() {
            return Err(Error::Completion);
        }
        match (kind, status, rest) {
            (5, 0, [_]) => return Ok(self.close()),
            (6, 0, []) => self.authenticated = true,
            (8, 0, [1 | 2]) => self.encrypted = true,
            (6, _, []) | (8, _, [_]) => {
                self.authenticated = false;
                self.encrypted = false;
                self.bonded = false;
                return Ok(self.keys.update(&BootReport::default()));
            }
            _ => return Err(Error::Completion),
        }
        Ok(KeyEvents::default())
    }

    /// Only complete, unicast ACL packets with a HIDP DATA input report
    /// (keyboard boot report ID 1). Never parse a continuation as a new SDU.
    pub fn input(&mut self, packet: &[u8]) -> Result<KeyEvents, Error> {
        if self.closed || !self.bonded {
            return Err(Error::Identity);
        }
        let (cid, body) = acl_payload(self.handle, packet)?;
        let [0xa1, 1, report @ ..] = body else {
            return Err(Error::Completion);
        };
        if cid != self.cid || report.len() != 8 || report[1] != 0 {
            return Err(Error::Completion);
        }
        let keys = BootReport::from_bytes(report).map_err(|_| Error::Completion)?;
        Ok(self.keys.update(&keys))
    }
}

/// A failed bootstrap requires a controller reset.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Input bytes were lost. Reset the H4 stream and the controller.
    Overrun,
    /// Transport or time source failure.
    Transport,
    /// The absolute command deadline expired.
    Timeout,
    /// Wrong event, length, opcode, command credits or status.
    Completion,
    /// Controller name differs from the approved patch manifest.
    Identity,
    /// Empty or truncated firmware.
    Firmware,
}

/// One legacy LE Advertising Report. Addresses remain in HCI byte order;
/// a report describes an observation only and confers no pairing authority.
pub struct Advertisement<'a> {
    /// Advertising event type, including scan responses.
    pub kind: u8,
    /// Public or random advertiser address.
    pub random: bool,
    /// Controller-supplied address.
    pub address: [u8; 6],
    /// Raw AD structures, limited to 31 bytes.
    pub data: &'a [u8],
    /// Signed signal level (127 if unavailable).
    pub rssi: i8,
}

/// Decode an H4 LE Meta event atomically. Validate all records before
/// reporting any of them so a truncated batch cannot partially escape.
pub fn le_reports<'a>(
    event: &'a [u8],
    mut report: impl FnMut(Advertisement<'a>),
) -> Result<(), Error> {
    let [4, 0x3e, len, 2, count, records @ ..] = event else {
        return Err(Error::Completion);
    };
    if usize::from(*len) != records.len() + 2 || *count == 0 {
        return Err(Error::Completion);
    }
    for deliver in [false, true] {
        let mut rest = records;
        for _ in 0..*count {
            let [
                kind @ 0..=4,
                ty @ 0..=1,
                a,
                b,
                c,
                d,
                e,
                f,
                n @ 0..=31,
                body @ ..,
            ] = rest
            else {
                return Err(Error::Completion);
            };
            let (data, tail) = body
                .split_at_checked(usize::from(*n))
                .ok_or(Error::Completion)?;
            let (rssi, next) = tail.split_first().ok_or(Error::Completion)?;
            if deliver {
                report(Advertisement {
                    kind: *kind,
                    random: *ty != 0,
                    address: [*a, *b, *c, *d, *e, *f],
                    data,
                    rssi: *rssi as i8,
                });
            }
            rest = next;
        }
        if !rest.is_empty() {
            return Err(Error::Completion);
        }
    }
    Ok(())
}

/// Nonblocking mini-UART owned by the platform service. Register offsets
/// are relative to AUX (not UART0); the callback serializes access with SPI.
/// A separate radio client should never receive the shared AUX MMIO page.
pub struct Aux<F>(F);

impl<F: FnMut(usize, Option<u32>) -> Result<u32, Error>> Aux<F> {
    /// Use a 32-bit read (`None`) or write (`Some`) register accessor.
    pub fn new(access: F) -> Self {
        Self(access)
    }

    /// Configure 8N1 with hardware RTS/CTS after the owner has reserved
    /// GPIO 30..33 and confirmed the overlay and fixed core clock.
    pub fn configure(&mut self, core_hz: u32, baud: u32) -> Result<(), Error> {
        if core_hz != 250_000_000 || !matches!(baud, 115_200 | 230_400) {
            return Err(Error::Transport);
        }
        let divisor = (core_hz + 4 * baud) / (8 * baud) - 1;
        let enabled = self.0(4, None)?;
        self.0(4, Some(enabled | 1))?;
        self.0(0x60, Some(0))?;
        self.0(0x44, Some(0))?;
        self.0(0x4c, Some(3))?;
        self.0(0x50, Some(0))?;
        self.0(0x48, Some(6))?;
        self.0(0x68, Some(divisor))?;
        // BCM2711 ARM Peripherals table 13: the BT UART handshake
        // signals CTS_N and RTS_N both assert low. Keep automatic flow
        // control with three free RX slots at the deassert threshold.
        const RX_TX_AUTO_FLOW: u32 = 0x0f;
        const RTS_LOW: u32 = 1 << 6;
        const CTS_LOW: u32 = 1 << 7;
        self.0(0x60, Some(RX_TX_AUTO_FLOW | RTS_LOW | CTS_LOW))?;
        Ok(())
    }

    fn status(&mut self) -> Result<u32, Error> {
        let status = self.0(0x54, None)?;
        if status & 2 != 0 {
            return Err(Error::Overrun);
        }
        Ok(status)
    }

    /// Read at most one byte. The caller owns the deadline and IRQ wait.
    pub fn try_read(&mut self) -> Result<Option<u8>, Error> {
        if self.status()? & 1 == 0 {
            return Ok(None);
        }
        Ok(Some(self.0(0x40, None)?.to_le_bytes()[0]))
    }

    /// Return false without consuming the byte if the FIFO is full.
    pub fn try_write(&mut self, byte: u8) -> Result<bool, Error> {
        if self.status()? & 0x20 == 0 {
            return Ok(false);
        }
        self.0(0x40, Some(u32::from(byte)))?;
        Ok(true)
    }

    /// Send a bootstrap command and receive one H4 event. The check callback
    /// must enforce a single absolute deadline across both halves, including
    /// partial FIFO progress. Reset the controller after any framing error.
    pub fn exchange(
        &mut self,
        command: &[u8],
        event: &mut [u8],
        mut check: impl FnMut() -> Result<(), Error>,
    ) -> Result<usize, Error> {
        if !matches!(command,[1,_,_,n,payload @ ..] if usize::from(*n)==payload.len()) {
            return Err(Error::Transport);
        }
        for &byte in command {
            loop {
                check()?;
                if self.try_write(byte)? {
                    break;
                }
            }
        }
        let mut decoder = H4::<258>::default();
        loop {
            check()?;
            if let Some(byte) = self.try_read()?
                && let Some(packet) = decoder.push(byte).map_err(|_| Error::Completion)?
            {
                if packet[0] != 4 {
                    return Err(Error::Completion);
                }
                event
                    .get_mut(..packet.len())
                    .ok_or(Error::Transport)?
                    .copy_from_slice(packet);
                return Ok(packet.len());
            }
        }
    }
}

fn command<'a>(
    uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
    record: &[u8],
    event: &'a mut [u8],
) -> Result<&'a [u8], Error> {
    let [lo, hi, len, args @ ..] = record else {
        return Err(Error::Firmware);
    };
    if args.len() != usize::from(*len) {
        return Err(Error::Firmware);
    }
    let mut frame = [0; 259];
    frame[0] = 1;
    frame[1..=record.len()].copy_from_slice(record);
    let n = uart(&frame[..=record.len()], event, 2000)?;
    match event.get(..n) {
        Some([4, 14, size, credits, a, b, 0, reply @ ..])
            if usize::from(*size) + 3 == n && *credits > 0 && a == lo && b == hi =>
        {
            Ok(reply)
        }
        _ => Err(Error::Completion),
    }
}

/// Identify the unpatched controller without sending a vendor command.
/// Return manufacturer, HCI revision and LMP subversion, never the address.
pub fn probe_version(
    uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
) -> Result<(u16, u16, u16), Error> {
    let mut event = [0; 258];
    command(uart, &[3, 12, 0], &mut event)?;
    let [_, a, b, _, c, d, e, f] = command(uart, &[1, 16, 0], &mut event)? else {
        return Err(Error::Completion);
    };
    Ok((
        u16::from_le_bytes([*c, *d]),
        u16::from_le_bytes([*a, *b]),
        u16::from_le_bytes([*e, *f]),
    ))
}

/// Submit one command at a time through the AUX transport. The caller supplies
/// an authenticated patch and exact controller name. Delays are milliseconds.
pub fn initialize(
    uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
    expected: &[u8],
    patch: &[u8],
    mut delay: impl FnMut(u32),
) -> Result<(), Error> {
    let commands = Hcd::new(patch).ok_or(Error::Firmware)?;
    let mut event = [0; 258];
    let reset = [3, 12, 0];
    command(uart, &reset, &mut event)?;
    let name = command(uart, &[20, 12, 0], &mut event)?;
    if expected.is_empty() || name.split(|byte| *byte == 0).next() != Some(expected) {
        return Err(Error::Identity);
    }
    command(uart, &[0x2e, 0xfc, 0], &mut event)?;
    delay(1000);
    for record in commands {
        command(uart, record, &mut event)?;
    }
    delay(4000);
    command(uart, &reset, &mut event)?;
    Ok(())
}

/// Configure passive LE discovery (10 ms window each 100 ms) or disable it.
pub fn scan_le(
    uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
    enable: bool,
) -> Result<(), Error> {
    let mut event = [0; 258];
    if enable {
        command(uart, &[0x0b, 0x20, 7, 0, 0xa0, 0, 16, 0, 0, 0], &mut event)?;
    }
    command(uart, &[0x0c, 0x20, 2, u8::from(enable), 1], &mut event)?;
    Ok(())
}
