// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Pi 4 radio attachment and transport helpers. No allocation or register access.

/// One pending bit per independently owned source of a level interrupt.
/// The caller serializes dispatch, removal and ACK under the same IRQ lock.
#[derive(Default)]
pub struct SharedLine {
    pending: u32,
}

impl SharedLine {
    /// Create an idle line.
    pub const fn new() -> Self {
        Self { pending: 0 }
    }

    /// Return just the consumers to notify. Disabled or pending sources do not fire.
    pub fn dispatch(&mut self, asserted: u32, enabled: u32) -> u32 {
        let fresh = asserted & enabled & !self.pending;
        self.pending |= fresh;
        fresh
    }

    /// True if no consumer holds the mask.
    pub fn idle(&self) -> bool {
        self.pending == 0
    }

    /// Only the last outstanding ACK may rearm the physical line.
    pub fn ack(&mut self, source: u32) -> bool {
        if !source.is_power_of_two() || self.pending & source == 0 {
            return false;
        }
        self.pending &= !source;
        self.idle()
    }

    /// Remove a quiesced source without dropping any other pending event.
    pub fn retire(&mut self, source: u32) -> bool {
        self.ack(source)
    }
}

/// Required board-specific bwfm files. Distribution is independent of the driver.
#[derive(Debug, PartialEq, Eq)]
pub struct WifiFirmware {
    /// SDIO device firmware.
    pub code: &'static str,
    /// Board-specific calibration data.
    pub nvram: &'static str,
    /// Regulatory data distributed with this executable.
    pub clm: &'static str,
}

/// Most-specific DT compatible for the supported onboard radio package.
pub const PI4_B: &str = "raspberrypi,4-model-b";

/// Match a probed chip, not the generic DT compatible. Rev 9 uses 43456.
/// Limit this profile to the Pi 4 B and its known 43455 revision.
pub fn wifi_firmware(chip: u32, revision: u8, board: &str) -> Option<WifiFirmware> {
    match (chip, revision, board) {
        (0x4345, 6, PI4_B) => Some(WifiFirmware {
            code: "brcmfmac43455-sdio.bin",
            nvram: "brcmfmac43455-sdio.raspberrypi,4-model-b.txt",
            clm: "cyfmac43455-sdio.clm_blob",
        }),
        _ => None,
    }
}

/// Invalid controller-to-host packet or insufficient receive storage.
#[derive(Debug, PartialEq, Eq)]
pub enum H4Error {
    /// Only events, ACL, SCO and ISO packets may arrive from a controller.
    BadType,
    /// The transport must reset before interpreting more bytes.
    TooLong,
}

/// Incremental HCI H4 receiver. Returned slices include the packet indicator.
pub struct H4<const N: usize> {
    bytes: [u8; N],
    used: usize,
    end: usize,
}

impl<const N: usize> Default for H4<N> {
    fn default() -> Self {
        Self {
            bytes: [0; N],
            used: 0,
            end: 0,
        }
    }
}

impl<const N: usize> H4<N> {
    /// True between frames, when no partial credit event needs finishing.
    pub fn at_boundary(&self) -> bool {
        self.used == 0
    }

    /// Feed one byte, preserving partial packets across reads. Reset the UART
    /// on framing errors: payload bytes are not safe packet boundaries.
    pub fn push(&mut self, byte: u8) -> Result<Option<&[u8]>, H4Error> {
        if self.used == 0 {
            self.end = match byte {
                2 | 5 => 5,
                3 => 4,
                4 => 3,
                _ => return Err(H4Error::BadType),
            };
        }
        let slot = self.bytes.get_mut(self.used).ok_or(H4Error::TooLong)?;
        *slot = byte;
        self.used += 1;
        if self.used == self.end {
            let header = self.bytes.get(..self.used).ok_or(H4Error::TooLong)?;
            let length = match header {
                [2, _, _, lo, hi] => u16::from_le_bytes([*lo, *hi]),
                [5, _, _, lo, hi] => u16::from_le_bytes([*lo, *hi]) & 0x3fff,
                [3, _, _, len] | [4, _, len] => u16::from(*len),
                _ => 0,
            };
            self.end += usize::from(length);
        }
        if self.end > N {
            self.used = 0;
            return Err(H4Error::TooLong);
        }
        if self.used != self.end {
            return Ok(None);
        }
        self.used = 0;
        Ok(self.bytes.get(..self.end))
    }
}

/// Prevalidated Broadcom HCD command stream. The caller must separately
/// authenticate the patch and match the controller identity before use.
pub struct Hcd<'a>(&'a [u8]);

impl<'a> Hcd<'a> {
    /// Validate every command before the first command can be sent.
    pub fn new(bytes: &'a [u8]) -> Option<Self> {
        let mut rest = bytes;
        while !rest.is_empty() {
            rest = rest.get(3 + usize::from(*rest.get(2)?)..)?;
        }
        (!bytes.is_empty()).then_some(Self(bytes))
    }
}

impl<'a> Iterator for Hcd<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        let size = 3 + usize::from(*self.0.get(2)?);
        let (command, rest) = self.0.split_at_checked(size)?;
        self.0 = rest;
        Some(command)
    }
}
