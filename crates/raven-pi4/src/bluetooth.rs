// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Broadcom bootstrap over H4. Sequence and settling delays follow NetBSD
//! usr.sbin/btattach/init_bcm43xx.c. Install the patch at bootstrap speed.
use crate::radio::H4;
#[cfg(any(test, feature = "bwfm", feature = "simulated-radio"))]
use crate::radio::Hcd;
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
        self.disconnect()
    }

    /// Drop the entire live channel on controller loss, retaining approval.
    pub fn disconnect(&mut self) -> KeyEvents {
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

/// Bluetooth enable output described by `shutdown-gpios` on the firmware
/// GPIO expander. DT polarity applies to the logical powered state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShutdownGpio {
    offset: u32,
    active_low: bool,
}

impl ShutdownGpio {
    /// The Raspberry Pi firmware expander has eight lines. For this output
    /// accept push-pull GPIOs only, with either DT polarity.
    pub fn from_cells(offset: u32, flags: u32) -> Option<Self> {
        (offset < 8 && flags <= 1).then_some(Self {
            offset,
            active_low: flags == 1,
        })
    }

    /// Offset in the firmware GPIO controller node.
    pub fn offset(self) -> u32 {
        self.offset
    }

    /// The validated GPIO flags cell.
    pub fn flags(self) -> u32 {
        u32::from(self.active_low)
    }

    /// Expander logic level for the desired powered state.
    pub fn level(self, powered: bool) -> bool {
        powered ^ self.active_low
    }
}

const AUX_IER: usize = 0x44;
const AUX_RX: u32 = 1;
const AUX_TX: u32 = 2;
const H4_COMMAND_CAPACITY: usize = 4 + u8::MAX as usize;

/// AUX timing for the board's fixed clock. Reject drift and divider errors
/// over 1% to leave margin for the remote oscillator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// Requested bits per second.
    pub baud: u32,
    /// Programmed 16-bit AUX divisor.
    pub divisor: u16,
    /// Calculated rate at the measured clock.
    pub actual: u32,
    /// Signed error in parts per million.
    pub ppm: i32,
}

impl Timing {
    /// Calculate the nearest 8x mini-UART divider without truncating the clock.
    pub fn calculate(core: u32, baud: u32) -> Result<Self, Error> {
        if core != 250_000_000 || !(115_200..=3_000_000).contains(&baud) {
            return Err(Error::Transport);
        }
        let n = (core + 4 * baud) / (8 * baud);
        let target = i64::from(n) * 8 * i64::from(baud);
        let ppm = ((i64::from(core) - target) * 1_000_000 / target) as i32;
        if ppm.abs() > 10_000 {
            return Err(Error::Transport);
        }
        Ok(Self {
            baud,
            divisor: (n - 1) as u16,
            actual: (core + 4 * n) / (8 * n),
            ppm,
        })
    }
}

/// One exclusive claim on the level interrupt of the AUX block.
pub trait AuxInterrupt {
    /// Wait for delivery within the remaining command budget.
    fn wait(&mut self, timeout_ms: u32) -> Result<(), Error>;
    /// Re-arm the line after draining or masking the UART source.
    fn ack(&mut self) -> Result<(), Error>;
}

/// Platform-owned UART after bootstrap. The shared interrupt also covers SPI.
pub struct AuxRx<F: FnMut(usize, Option<u32>) -> Result<u32, Error>> {
    uart: Aux<F>,
    active: bool,
    tx: [u8; H4_COMMAND_CAPACITY],
    sent: usize,
    end: usize,
}

impl<F: FnMut(usize, Option<u32>) -> Result<u32, Error>> AuxRx<F> {
    /// Sample the FIFO itself at an ownership boundary. IRQ delivery can
    /// lag the data-ready bit, including while the level source is masked.
    pub fn rx_pending(&mut self) -> Result<bool, Error> {
        if !self.active {
            return Err(Error::Transport);
        }
        Ok(self.uart.status()? & 1 != 0)
    }

    /// Drain using LSR even before the shared AUX IRQ has been delivered.
    pub fn drain_fifo(&mut self, bytes: &mut [u8]) -> Result<usize, Error> {
        if !self.active || bytes.is_empty() {
            return Err(Error::Transport);
        }
        for (i, slot) in bytes.iter_mut().enumerate() {
            let Some(byte) = self.uart.try_read()? else {
                return Ok(i);
            };
            *slot = byte;
        }
        Ok(bytes.len())
    }

    /// True when another complete host packet can be queued.
    pub fn tx_idle(&self) -> bool {
        self.active && self.end == 0
    }

    /// Feed a caller-owned H4 packet across TX interrupts. This path is
    /// independent of the small keyboard command slot and admits full ACLs.
    /// The caller retains the suffix and the controller credit until complete.
    pub fn send_fragment(&mut self, bytes: &[u8]) -> Result<usize, Error> {
        if !self.tx_idle() {
            return Err(Error::Transport);
        }
        let mut n = 0;
        for &b in bytes {
            if !self.uart.try_write(b)? {
                break;
            }
            n += 1;
        }
        (self.uart.0)(
            AUX_IER,
            Some(if n == bytes.len() {
                AUX_RX
            } else {
                AUX_RX | AUX_TX
            }),
        )?;
        Ok(n)
    }

    /// Whether CTS is currently asserted (active low).
    pub fn clear_to_send(&mut self) -> Result<bool, Error> {
        // AUX_MU_MSR bit 4 is the inverse of the physical CTS_N input.
        Ok((self.uart.0)(0x58, None)? & (1 << 4) != 0)
    }

    /// Switch an idle, patched controller without dropping BT_ON. The owner
    /// must stop discovery and finish all outstanding transfers first.
    pub fn retime(
        &mut self,
        core: u32,
        baud: u32,
        irq: &mut impl AuxInterrupt,
        remaining: impl FnMut() -> Result<u32, Error>,
    ) -> Result<Timing, Error> {
        if !self.active || !self.tx_idle() || self.uart.status()? & 0x41 != 0x40 {
            return Err(Error::Transport);
        }
        self.stop()?;
        let timing = self.uart.change_speed(core, baud, irq, remaining)?;
        (self.uart.0)(AUX_IER, Some(AUX_RX))?;
        self.active = true;
        Ok(timing)
    }

    /// Accept a complete HCI command or ACL packet into the single pending
    /// slot. `false` leaves the old packet and the FIFO untouched.
    pub fn queue_tx(&mut self, packet: &[u8]) -> Result<bool, Error> {
        if !self.active || packet.len() > self.tx.len() {
            return Err(Error::Transport);
        }
        let valid = match packet {
            [1, _, _, n, data @ ..] => usize::from(*n) == data.len(),
            [2, _, _, lo, hi, data @ ..] => {
                usize::from(u16::from_le_bytes([*lo, *hi])) == data.len()
            }
            _ => false,
        };
        if !valid {
            return Err(Error::Transport);
        }
        if self.end != 0 {
            return Ok(false);
        }
        if let Err(error) = (self.uart.0)(AUX_IER, Some(AUX_RX | AUX_TX)) {
            self.stop()?;
            return Err(error);
        }
        self.tx[..packet.len()].copy_from_slice(packet);
        self.end = packet.len();
        Ok(true)
    }

    /// Move at most `budget` bytes into the hardware FIFO. Partial writes
    /// keep the exact suffix queued; a failed write retires the transport.
    pub fn drain_tx(&mut self, budget: usize) -> Result<usize, Error> {
        if !self.active {
            return Err(Error::Transport);
        }
        let start = self.sent;
        let end = self.end.min(start.saturating_add(budget));
        while self.sent < end {
            match self.uart.try_write(self.tx[self.sent]) {
                Ok(false) => break,
                Ok(true) => {
                    self.tx[self.sent] = 0;
                    self.sent += 1;
                }
                Err(error) => {
                    self.stop()?;
                    return Err(error);
                }
            }
        }
        let sent = self.sent - start;
        if self.end != 0 && self.sent == self.end {
            if let Err(error) = (self.uart.0)(AUX_IER, Some(AUX_RX)) {
                self.stop()?;
                return Err(error);
            }
            self.sent = 0;
            self.end = 0;
        }
        Ok(sent)
    }

    /// Drain at most one caller buffer before acknowledging the level IRQ.
    /// On error discard the whole buffer and notify the H4 consumer of loss.
    pub fn drain(&mut self, bytes: &mut [u8]) -> Result<usize, Error> {
        if !self.active || bytes.is_empty() {
            return Err(Error::Transport);
        }
        let result = self.read_pending(bytes);
        if result.is_err() {
            self.stop()?;
        }
        result
    }

    fn read_pending(&mut self, bytes: &mut [u8]) -> Result<usize, Error> {
        if (self.uart.0)(0, None)? & 1 == 0 {
            return Ok(0);
        }
        self.drain_fifo(bytes)
    }

    /// Mask only the mini-UART. A failed mask requires platform recovery.
    pub fn stop(&mut self) -> Result<(), Error> {
        self.discard();
        (self.uart.0)(AUX_IER, Some(0))?;
        Ok(())
    }

    /// Retire the asynchronous stream and disable the mini-UART's RX and TX
    /// before the platform owner recovers the controller.
    pub fn quiesce(&mut self) -> Result<(), Error> {
        self.discard();
        self.uart.quiesce()
    }

    fn discard(&mut self) {
        self.active = false;
        self.tx.fill(0);
        self.sent = 0;
        self.end = 0;
    }
}

impl<F: FnMut(usize, Option<u32>) -> Result<u32, Error>> Drop for AuxRx<F> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.stop();
        }
    }
}

impl<F: FnMut(usize, Option<u32>) -> Result<u32, Error>> Aux<F> {
    /// After registering the shared interrupt, arm RX. TX remains masked
    /// until a complete outgoing packet has been queued.
    pub fn receive_irq(mut self) -> Result<AuxRx<F>, Error> {
        self.0(AUX_IER, Some(AUX_RX))?;
        Ok(AuxRx {
            uart: self,
            active: true,
            tx: [0; H4_COMMAND_CAPACITY],
            sent: 0,
            end: 0,
        })
    }

    /// Use a 32-bit read (`None`) or write (`Some`) register accessor.
    pub fn new(access: F) -> Self {
        Self(access)
    }

    /// Isolate the UART from an interrupted H4 exchange. Preserve SPI and
    /// the shared AUX enable register. `configure` clears both FIFOs.
    pub fn quiesce(&mut self) -> Result<(), Error> {
        self.0(AUX_IER, Some(0))?;
        self.0(0x60, Some(0))?;
        Ok(())
    }

    /// Configure 8N1 with hardware RTS/CTS after the owner has reserved
    /// GPIO 30..33 and confirmed the overlay and fixed core clock.
    pub fn configure(&mut self, core_hz: u32, baud: u32) -> Result<(), Error> {
        if !matches!(
            baud,
            115_200 | 230_400 | 460_800 | 921_600 | 1_500_000 | 2_000_000 | 3_000_000
        ) {
            return Err(Error::Transport);
        }
        let divisor = u32::from(Timing::calculate(core_hz, baud)?.divisor);
        let enabled = self.0(4, None)?;
        self.0(4, Some(enabled | 1))?;
        self.quiesce()?;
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

    /// After authenticated patching only. An error after FC18 requires a
    /// hardware reset, never a speculative command at a different speed.
    pub fn change_speed(
        &mut self,
        core: u32,
        baud: u32,
        irq: &mut impl AuxInterrupt,
        mut remaining: impl FnMut() -> Result<u32, Error>,
    ) -> Result<Timing, Error> {
        let timing = Timing::calculate(core, baud)?;
        if !matches!(baud, 115_200 | 230_400 | 460_800 | 921_600 | 1_500_000) {
            return Err(Error::Transport);
        }
        let mut event = [0; 258];
        let mut cmd = [0x18, 0xfc, 6, 0, 0, 0, 0, 0, 0];
        cmd[5..].copy_from_slice(&baud.to_le_bytes());
        let ack = command(
            &mut |c, e, _| self.exchange_irq(c, e, &mut remaining, irq),
            &cmd,
            &mut event,
        )?;
        // A complete response implies the peer consumed every command byte.
        // Check transmitter empty (including shift register), no stale RX.
        if !ack.is_empty() || self.status()? & 0x41 != 0x40 {
            return Err(Error::Completion);
        }
        self.configure(core, baud)?;
        if self.0(0x68, None)? != u32::from(timing.divisor) || self.0(0x60, None)? & 0xcf != 0xcf {
            return Err(Error::Transport);
        }
        let version = command(
            &mut |c, e, _| self.exchange_irq(c, e, &mut remaining, irq),
            &[1, 16, 0],
            &mut event,
        )?;
        if version.len() != 8 {
            return Err(Error::Completion);
        }
        Ok(timing)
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
        self.send_command(command, &mut check)?;
        self.read_event(event, &mut check, |aux, check| {
            check()?;
            aux.try_read()
        })
    }

    /// Bootstrap exchange on an exclusive level IRQ. Drain the RX FIFO
    /// before re-arming delivery; mask RX before the final ACK.
    pub fn exchange_irq(
        &mut self,
        command: &[u8],
        event: &mut [u8],
        mut remaining: impl FnMut() -> Result<u32, Error>,
        irq: &mut impl AuxInterrupt,
    ) -> Result<usize, Error> {
        let mut budget = || match remaining()? {
            0 => Err(Error::Timeout),
            time => Ok(time),
        };
        if !matches!(command,[1,_,_,n,payload @ ..] if usize::from(*n)==payload.len()) {
            return Err(Error::Transport);
        }
        // A patch record can be 259 bytes. Sleep on TX space instead of
        // polling the LSR while an eight-byte FIFO empties or CTS stalls.
        let mut sent = 0;
        while sent < command.len() {
            let left = budget()?;
            if self.try_write(command[sent])? {
                sent += 1;
                continue;
            }
            self.0(AUX_IER, Some(AUX_TX))?;
            let wake = irq.wait(left);
            self.0(AUX_IER, Some(0))?;
            irq.ack()?;
            wake?;
        }
        self.0(AUX_IER, Some(AUX_RX))?;
        let mut need_irq = true;
        let result = self.read_event(event, &mut budget, |aux, budget| {
            let left = budget()?;
            if need_irq {
                irq.wait(left)?;
                budget()?;
                need_irq = false;
            }
            let byte = aux.try_read()?;
            if byte.is_none() {
                irq.ack()?;
                need_irq = true;
            }
            Ok(byte)
        });
        self.0(AUX_IER, Some(0))?;
        irq.ack()?;
        budget()?;
        result
    }

    fn send_command(
        &mut self,
        command: &[u8],
        mut check: impl FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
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
        Ok(())
    }

    fn read_event<T, C: FnMut() -> Result<T, Error>>(
        &mut self,
        event: &mut [u8],
        check: &mut C,
        mut next: impl FnMut(&mut Self, &mut C) -> Result<Option<u8>, Error>,
    ) -> Result<usize, Error> {
        let mut decoder = H4::<258>::default();
        loop {
            if let Some(byte) = next(self, check)?
                && let Some(packet) = decoder.push(byte).map_err(|_| Error::Completion)?
            {
                // A preemption or the final register read can cross the
                // command deadline. Do not publish a late completion.
                check()?;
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

/// Host deadline for a local HCI command response.
pub const HCI_COMMAND_TIMEOUT_MS: u32 = 2000;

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
    let n = uart(&frame[..=record.len()], event, HCI_COMMAND_TIMEOUT_MS)?;
    match event.get(..n) {
        Some([4, 14, size, credits, a, b, 0, reply @ ..])
            if usize::from(*size) + 3 == n && *credits > 0 && a == lo && b == hi =>
        {
            Ok(reply)
        }
        _ => Err(Error::Completion),
    }
}

// NetBSD sys/netbt/hci.h: hci_reset_rp is exactly one status byte,
// already consumed by command().
fn reset(
    uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
    event: &mut [u8],
) -> Result<(), Error> {
    if !command(uart, &[3, 12, 0], event)?.is_empty() {
        return Err(Error::Completion);
    }
    Ok(())
}

/// Identify the unpatched controller without sending a vendor command.
/// Return manufacturer, HCI revision and LMP subversion, never the address.
pub fn probe_version(
    uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
) -> Result<(u16, u16, u16), Error> {
    let mut event = [0; 258];
    reset(uart, &mut event)?;
    let [_, a, b, _, c, d, e, f] = command(uart, &[1, 16, 0], &mut event)? else {
        return Err(Error::Completion);
    };
    Ok((
        u16::from_le_bytes([*c, *d]),
        u16::from_le_bytes([*a, *b]),
        u16::from_le_bytes([*e, *f]),
    ))
}

/// Filename for the BCM4345C0 ROM in the reviewed Cypress inventory.
pub const PATCH: &str = "BCM4345C0.hcd";

/// Select the board's candidate file. The controller still has to match
/// the ROM version and complete Local Name on the installation transport.
pub fn patch_for_board(board: &str) -> Option<&'static str> {
    (board == crate::radio::PI4_B).then_some(PATCH)
}

fn local_name<'a>(
    uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
    event: &'a mut [u8],
) -> Result<&'a [u8], Error> {
    // NetBSD sys/netbt/hci.h: HCI_CMD_READ_LOCAL_NAME returns exactly
    // HCI_UNIT_NAME_SIZE bytes. Never interpret a short completion as a name.
    let field: &[u8; 248] = command(uart, &[20, 12, 0], event)?
        .try_into()
        .map_err(|_| Error::Completion)?;
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    if end == 0 || field[end..].iter().any(|&b| b != 0) {
        return Err(Error::Identity);
    }
    Ok(&field[..end])
}

/// Read-only identification result after a standard HCI reset. Never log
/// arbitrary Local Name bytes or use them to construct a filesystem path.
#[derive(Debug, PartialEq, Eq)]
pub struct Identity {
    /// Manufacturer, HCI revision and LMP subversion from the ROM.
    pub version: (u16, u16, u16),
    /// Approved filename only when version and Local Name agree.
    pub patch: Option<&'static str>,
}

/// Cross-check Read Local Version with the name used by NetBSD btattach.
/// Raspberry Pi Linux btbcm.c maps LMP 0x6119 to BCM4345C0 (not C5).
pub fn probe_identity(
    uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
) -> Result<Identity, Error> {
    let version = probe_version(uart)?;
    let mut event = [0; 258];
    let name = local_name(uart, &mut event)?;
    let patch = (version == (0x000f, 0, 0x6119)
        && PATCH.as_bytes().strip_suffix(b".hcd") == Some(name))
    .then_some(PATCH);
    Ok(Identity { version, patch })
}

/// An authenticated, completely framed HCD stream.
#[cfg(feature = "bwfm")]
pub struct Patch<'a>(Hcd<'a>);

#[cfg(feature = "bwfm")]
impl<'a> Patch<'a> {
    pub(crate) fn parse(bytes: &'a [u8]) -> Result<Self, Error> {
        Hcd::new(bytes).map(Self).ok_or(Error::Firmware)
    }

    /// Apply to the same controller just identified. `remaining` reads the
    /// time left in milliseconds from one absolute monotonic deadline. UART
    /// must honor the supplied limit and `delay` must complete or fail.
    /// A failed download requires independent platform reset before reuse.
    pub fn install(
        self,
        uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
        remaining: impl Fn() -> Result<u32, Error>,
        mut delay: impl FnMut(u32) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let budget = || match remaining()? {
            0 => Err(Error::Timeout),
            ms => Ok(ms),
        };
        let mut bounded = |frame: &[u8], event: &mut [u8], limit: u32| {
            let n = uart(frame, event, limit.min(budget()?))?;
            budget()?;
            Ok(n)
        };
        if probe_identity(&mut bounded)?.patch != Some(PATCH) {
            return Err(Error::Identity);
        }
        apply(&mut bounded, self.0, |ms| {
            if budget()? <= ms {
                return Err(Error::Timeout);
            }
            delay(ms)?;
            budget()?;
            Ok(())
        })
    }
}

/// Synthetic H4 exerciser. No physical target enables this fixture feature.
#[cfg(any(test, feature = "simulated-radio"))]
pub fn initialize(
    uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
    expected: &[u8],
    patch: &[u8],
    mut delay: impl FnMut(u32),
) -> Result<(), Error> {
    let commands = Hcd::new(patch).ok_or(Error::Firmware)?;
    let mut event = [0; 258];
    reset(uart, &mut event)?;
    if local_name(uart, &mut event)? != expected {
        return Err(Error::Identity);
    }
    apply(uart, commands, |ms| {
        delay(ms);
        Ok(())
    })
}

#[cfg(any(test, feature = "bwfm", feature = "simulated-radio"))]
fn apply(
    uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
    commands: Hcd<'_>,
    mut delay: impl FnMut(u32) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut event = [0; 258];
    command(uart, &[0x2e, 0xfc, 0], &mut event)?;
    delay(1000)?;
    for record in commands {
        command(uart, record, &mut event)?;
    }
    delay(4000)?;
    reset(uart, &mut event)
}

/// Read BR/EDR ACL payload size and controller buffer count after reset.
/// NetBSD sys/netbt/hci.h, hci_read_buffer_size_rp (excluding status).
pub fn acl_buffers(
    uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
) -> Result<(u16, u16), Error> {
    let mut event = [0; 258];
    let [a, b, _, c, d, _, _] = command(uart, &[5, 16, 0], &mut event)? else {
        return Err(Error::Completion);
    };
    match (u16::from_le_bytes([*a, *b]), u16::from_le_bytes([*c, *d])) {
        (0, _) | (_, 0) => Err(Error::Completion),
        limits => Ok(limits),
    }
}

/// Read the BR/EDR Connection Accept Timeout, rounded up to milliseconds.
pub fn connection_accept_timeout(
    uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
) -> Result<u32, Error> {
    let mut event = [0; 258];
    let [lo, hi] = command(uart, &[0x15, 0x0c, 0], &mut event)? else {
        return Err(Error::Completion);
    };
    // Bluetooth Core, Vol 4 Part E, 7.3.13: 625 µs per baseband slot.
    let slots = u32::from(u16::from_le_bytes([*lo, *hi]));
    if !(1..=0xb540).contains(&slots) {
        return Err(Error::Completion);
    }
    Ok((slots * 625).div_ceil(1000))
}

/// Enable BR/EDR page scan without enabling inquiry scan.
pub fn enable_page_scan(
    uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
) -> Result<(), Error> {
    let mut event = [0; 258];
    if !command(uart, &[0x1a, 0x0c, 1, 2], &mut event)?.is_empty() {
        return Err(Error::Completion);
    }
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
