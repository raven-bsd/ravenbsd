// SPDX-License-Identifier: BSD-3-Clause
//! Broadcom bootstrap over H4. Sequence and settling delays follow NetBSD
//! usr.sbin/btattach/init_bcm43xx.c. Keep the bootstrap baud rate throughout.
use crate::radio::{H4, Hcd};

/// A failed bootstrap requires a controller reset.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Input bytes were lost. Reset the H4 stream and the controller.
    Overrun,
    /// Timeout or transport failure.
    Transport,
    /// Wrong event, length, opcode, command credits or status.
    Completion,
    /// Controller name differs from the approved patch manifest.
    Identity,
    /// Empty or truncated firmware.
    Firmware,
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
        self.0(0x60, Some(0xf))?;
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

    /// Send a bootstrap command and receive one H4 event. The wait callback
    /// must enforce a single absolute deadline across both halves, including
    /// partial FIFO progress. Reset the controller after any framing error.
    pub fn exchange(
        &mut self,
        command: &[u8],
        event: &mut [u8],
        mut wait: impl FnMut() -> Result<(), Error>,
    ) -> Result<usize, Error> {
        if !matches!(command,[1,_,_,n,payload @ ..] if usize::from(*n)==payload.len()) {
            return Err(Error::Transport);
        }
        for &byte in command {
            while !self.try_write(byte)? {
                wait()?;
            }
        }
        let mut decoder = H4::<258>::default();
        loop {
            if let Some(byte) = self.try_read()? {
                if let Some(packet) = decoder.push(byte).map_err(|_| Error::Completion)? {
                    if packet[0] != 4 {
                        return Err(Error::Completion);
                    }
                    event
                        .get_mut(..packet.len())
                        .ok_or(Error::Transport)?
                        .copy_from_slice(packet);
                    return Ok(packet.len());
                }
            } else {
                wait()?;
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
