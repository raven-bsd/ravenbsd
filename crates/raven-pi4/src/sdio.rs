// SPDX-License-Identifier: BSD-3-Clause
//! SDIO transport for the non-removable WLAN card. The host callback issues
//! one bounded command on the WLAN controller only. Command fields follow
//! NetBSD sys/dev/sdmmc/sdmmc_ioreg.h; use the existing SDHCI encoder.
use crate::command::{DataDirection, encode_registers};
use crate::{DataTransfer, EncodedCommand, ResponseKind};

/// Controllers feeding the BCM2711 MMC interrupt OR gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Controller {
    /// Root storage.
    Emmc2,
    /// Onboard wireless.
    Sdio,
}

/// Single-use delivery token. The trusted owner determines the controller
/// from the caller's handle, never from a caller-selected controller number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Delivery {
    source: Controller,
    sequence: u64,
}

/// Serialized SDHCI demultiplexer. Only the trusted host may touch signal
/// enables. Keep a stuck source masked locally so the GIC can be rearmed
/// immediately for the other controller.
#[derive(Default)]
pub struct SharedHosts {
    line: crate::radio::SharedLine,
    sequence: u64,
    pending: [Option<(Delivery, u32)>; 2],
}

impl SharedHosts {
    /// Inspect combined normal/error status and signal-enable words. Mask
    /// before delivery, reading back the write before the physical ACK.
    /// No W1C status register is written here.
    pub fn dispatch(
        &mut self,
        mut status: impl FnMut(Controller) -> u32,
        mut signals: impl FnMut(Controller, Option<u32>) -> u32,
    ) -> [Option<Delivery>; 2] {
        let mut deliveries = [None; 2];
        for source in [Controller::Emmc2, Controller::Sdio] {
            let index = source as usize;
            if self.pending[index].is_some() {
                continue;
            }
            let mask = signals(source, None);
            if mask == 0 || status(source) & mask == 0 {
                continue;
            }
            let bit = 1 << index;
            if self.line.dispatch(bit, bit) == 0 {
                continue;
            }
            signals(source, Some(0));
            self.sequence = self.sequence.wrapping_add(1);
            let delivery = Delivery {
                source,
                sequence: self.sequence,
            };
            self.pending[index] = Some((delivery, mask));
            deliveries[index] = Some(delivery);
        }
        deliveries
    }

    /// Restore only the completing source's signal mask, under the same lock.
    /// A latched late completion then asserts the level again.
    pub fn complete(&mut self, source: Controller, delivery: Delivery) -> Option<u32> {
        let entry = &mut self.pending[source as usize];
        let (expected, mask) = (*entry)?;
        if expected != delivery {
            return None;
        }
        *entry = None;
        self.line.ack(1 << source as usize);
        Some(mask)
    }

    /// Invalidate outstanding delivery on exit; leave local signals disabled
    /// until the controller is reset and initialized by its new owner.
    pub fn retire(&mut self, source: Controller) {
        self.pending[source as usize] = None;
        self.line.retire(1 << source as usize);
    }
}

/// Transport and card failures. A failed operation never falls back to EMMC2.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Host or card did not become ready.
    Timeout,
    /// R5 error, invalid RCA or malformed CIS.
    Protocol,
    /// Unsupported vendor/product, voltage or function count.
    Unsupported,
    /// Invalid address, function or transfer length.
    Range,
    /// Firmware identity, board data or controller RAM verification failed.
    Firmware,
}

/// Convert NetBSD's bwfm text format into NUL-separated settings, a
/// terminating zero word boundary and the little-endian word count token.
#[cfg(any(test, feature = "bwfm"))]
pub(crate) fn pack_nvram<'a>(input: &[u8], out: &'a mut [u8]) -> Result<&'a [u8], Error> {
    let mut end = 0;
    for line in input.split(|b| *b == b'\n') {
        let line = line.trim_ascii();
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        if !line.contains(&b'=') || line[0] == b'=' {
            return Err(Error::Firmware);
        }
        for &byte in line {
            if byte == b' ' {
                continue;
            }
            if !byte.is_ascii_graphic() {
                return Err(Error::Firmware);
            }
            *out.get_mut(end).ok_or(Error::Range)? = byte;
            end += 1;
        }
        *out.get_mut(end).ok_or(Error::Range)? = 0;
        end += 1;
    }
    if end == 0 {
        return Err(Error::Firmware);
    }
    let padded = (end + 1).next_multiple_of(4);
    let words = u16::try_from(padded / 4).map_err(|_| Error::Range)?;
    let token = u32::from(words) | (u32::from(!words) << 16);
    out.get_mut(end..padded).ok_or(Error::Range)?.fill(0);
    out.get_mut(padded..padded + 4)
        .ok_or(Error::Range)?
        .copy_from_slice(&token.to_le_bytes());
    Ok(&out[..padded + 4])
}

/// Stage and verify the BCM4345 rev 6 RAM image while the CPU is held in
/// reset. The caller must own the clock/reset sequence and supply discovered
/// TCM size and a function-1 `Card::backplane` callback. This never starts
/// the CPU, enables RF, selects a region or grants redistribution rights.
/// Returns the reset vector only after both readbacks match.
#[cfg(feature = "bwfm")]
pub fn download(
    chip: (u32, u8),
    board: &str,
    ram_bytes: u32,
    code: &[u8],
    calibration: &[u8],
    mut backplane: impl FnMut(u32, bool, &mut [u8]) -> Result<(), Error>,
) -> Result<u32, Error> {
    use sha2::{Digest, Sha256};
    // NetBSD 36eddebcc36c, external/broadcom/bwfm/dist. Pin both files
    // before issuing any command. The device's own CIS ID is insufficient.
    const CODE: [u8; 32] = [
        213, 131, 165, 160, 225, 229, 35, 219, 162, 79, 7, 119, 29, 153, 221, 40, 29, 84, 13, 54,
        117, 197, 211, 188, 217, 185, 145, 198, 233, 127, 167, 69,
    ];
    const NVRAM: [u8; 32] = [
        217, 10, 197, 124, 240, 30, 147, 52, 239, 27, 206, 48, 242, 203, 0, 70, 12, 233, 16, 216,
        65, 127, 247, 186, 108, 250, 70, 2, 18, 189, 117, 115,
    ];
    const BASE: u32 = 0x198000;
    if crate::radio::wifi_firmware(chip.0, chip.1, board).is_none()
        || Sha256::digest(code)[..] != CODE
        || Sha256::digest(calibration)[..] != NVRAM
    {
        return Err(Error::Firmware);
    }
    let mut scratch = [0; 2048];
    let nvram = pack_nvram(calibration, &mut scratch)?;
    if !ram_bytes.is_multiple_of(4)
        || ram_bytes > 0xc0000
        || code.len().next_multiple_of(4) + nvram.len() > ram_bytes as usize
    {
        return Err(Error::Range);
    }
    // bwfm_chip_tcm_rambase and bwfm_sdio_load_microcode: code starts at
    // RAM base; the last four bytes of TCM hold the NVRAM length token.
    let nv_addr = BASE + ram_bytes - nvram.len() as u32;
    let mut buffer = [0; 512];
    for (base, bytes) in [(BASE, code), (nv_addr, nvram)] {
        for write in [true, false] {
            for (i, chunk) in bytes.chunks(512).enumerate() {
                let part = &mut buffer[..chunk.len().next_multiple_of(4)];
                part.fill(0);
                if write {
                    part[..chunk.len()].copy_from_slice(chunk);
                }
                backplane(base + (i as u32) * 512, write, part)?;
                if !write
                    && (!part.starts_with(chunk) || part[chunk.len()..].iter().any(|&v| v != 0))
                {
                    return Err(Error::Firmware);
                }
            }
        }
    }
    Ok(u32::from_le_bytes(
        code[..4].try_into().map_err(|_| Error::Firmware)?,
    ))
}

/// Selected SDIO card and the block sizes of enabled functions.
pub struct Card<'a, H> {
    host: &'a mut H,
    product: u16,
    functions: u8,
    blocks: [u16; 8],
}

fn r5(value: u32) -> Result<u8, Error> {
    if value & 0xcb00 != 0 {
        return Err(Error::Protocol);
    }
    Ok(value.to_le_bytes()[0])
}

impl<'a, H: FnMut(EncodedCommand, &mut [u8]) -> Result<u32, Error>> Card<'a, H> {
    /// Query voltage, negotiate IO readiness, select RCA and read the common
    /// CIS MANFID. R4 uses R3's SDHCI flags; R5 uses R1's flags.
    pub fn probe(host: &'a mut H, attempts: u16) -> Result<Self, Error> {
        let mut issue =
            |index, arg, response| host(encode_registers(index, arg, response, None), &mut []);
        let ocr = issue(5, 0, ResponseKind::R3)?;
        let voltage = ocr & 0x00ff_8000;
        let functions = ((ocr >> 28) & 7) as u8;
        if voltage == 0 || functions < 2 {
            return Err(Error::Unsupported);
        }
        let mut ready = false;
        for _ in 0..attempts {
            if issue(5, voltage, ResponseKind::R3)? & (1 << 31) != 0 {
                ready = true;
                break;
            }
        }
        if !ready {
            return Err(Error::Timeout);
        }
        let r6 = issue(3, 0, ResponseKind::R6)?;
        let rca = r6 & 0xffff_0000;
        if rca == 0 || r6 & 0xe000 != 0 {
            return Err(Error::Protocol);
        }
        if issue(7, rca, ResponseKind::R1b)? & 0xfdff_e008 != 0 {
            return Err(Error::Protocol);
        }
        let mut card = Self {
            host,
            functions,
            product: 0,
            blocks: [0; 8],
        };
        let mut ptr = 0;
        for byte in 0..3 {
            ptr |= u32::from(card.direct(0, 9 + byte, None)?) << (byte * 8);
        }
        if ptr == 0 {
            return Err(Error::Protocol);
        }
        for _ in 0..128 {
            let code = card.direct(0, ptr, None)?;
            ptr += 1;
            if code == 0xff {
                break;
            }
            if code == 0 {
                continue;
            }
            let size = card.direct(0, ptr, None)?;
            ptr += 1;
            if code == 0x20 && size >= 4 {
                let mut read = |offset| card.direct(0, ptr + offset, None);
                let vendor = u16::from_le_bytes([read(0)?, read(1)?]);
                let product = u16::from_le_bytes([read(2)?, read(3)?]);
                if vendor != 0x02d0 || !matches!(product, 0x4345 | 0xa9bf) {
                    return Err(Error::Unsupported);
                }
                card.product = product;
                return Ok(card);
            }
            ptr += u32::from(size);
        }
        Err(Error::Protocol)
    }

    /// SDIO product ID, independent of the chip revision read on the backplane.
    pub fn product(&self) -> u16 {
        self.product
    }

    /// Read ChipCommon over the function-1 backplane window. The upper
    /// bits include the bus type and package; only bits 19:16 are revision.
    pub fn bwfm_chip(&mut self) -> Result<(u32, u8), Error> {
        let mut bytes = [0; 4];
        self.backplane(0x1800_0000, false, &mut bytes)?;
        let raw = u32::from_le_bytes(bytes);
        Ok((raw & 0xffff, bytes[2] & 0xf))
    }

    /// Access word-aligned backplane memory, changing windows at each 32 KiB
    /// boundary. Require the caller to supply any firmware padding explicitly.
    pub fn backplane(
        &mut self,
        mut address: u32,
        write: bool,
        mut data: &mut [u8],
    ) -> Result<(), Error> {
        let length = u32::try_from(data.len()).map_err(|_| Error::Range)?;
        if self.blocks[1] == 0
            || length == 0
            || (address | length) & 3 != 0
            || address.checked_add(length - 1).is_none()
        {
            return Err(Error::Range);
        }
        while !data.is_empty() {
            let offset = address & 0x7fff;
            let [_, low, mid, high] = (address & !0x7fff).to_le_bytes();
            for (reg, value) in [(0x1000a, low), (0x1000b, mid), (0x1000c, high)] {
                self.direct(1, reg, Some(value))?;
            }
            let size = data.len().min(0x8000 - offset as usize);
            let (page, rest) = data.split_at_mut(size);
            let mut reg = offset | 0x8000;
            for chunk in page.chunks_mut(512) {
                self.transfer(1, reg, true, write, chunk)?;
                reg += chunk.len() as u32;
            }
            data = rest;
            if !data.is_empty() {
                address += size as u32;
            }
        }
        Ok(())
    }

    /// CMD52 register read or write.
    pub fn direct(&mut self, function: u8, reg: u32, write: Option<u8>) -> Result<u8, Error> {
        if function > self.functions || reg >= 0x20000 {
            return Err(Error::Range);
        }
        let arg = u32::from(function) << 28
            | reg << 9
            | write.map_or(0, |byte| 1 << 31 | u32::from(byte));
        r5((self.host)(
            encode_registers(52, arg, ResponseKind::R1, None),
            &mut [],
        )?)
    }

    /// Set FBR block size and wait for IO_READY. Undo our enable bit on timeout.
    pub fn enable(&mut self, function: u8, size: u16, attempts: u16) -> Result<(), Error> {
        if function == 0 || function > self.functions || !(1..=512).contains(&size) {
            return Err(Error::Range);
        }
        let base = u32::from(function) * 256 + 16;
        let [lo, hi] = size.to_le_bytes();
        self.blocks[usize::from(function)] = 0;
        self.direct(0, base, Some(lo))?;
        self.direct(0, base + 1, Some(hi))?;
        let old = self.direct(0, 2, None)?;
        let mask = 1 << function;
        self.direct(0, 2, Some(old | mask))?;
        for _ in 0..attempts {
            if self.direct(0, 3, None)? & mask != 0 {
                self.blocks[usize::from(function)] = size;
                return Ok(());
            }
        }
        self.direct(0, 2, Some(old))?;
        Err(Error::Timeout)
    }

    /// Issue CMD53 with exact byte or block length. Zero count means 512
    /// bytes only in byte mode; never request an indefinite block transfer.
    pub fn transfer(
        &mut self,
        function: u8,
        reg: u32,
        increment: bool,
        write: bool,
        data: &mut [u8],
    ) -> Result<(), Error> {
        let size = *self.blocks.get(usize::from(function)).ok_or(Error::Range)?;
        let len = u32::try_from(data.len()).map_err(|_| Error::Range)?;
        if size == 0 || len == 0 || reg >= 0x20000 || (increment && len > 0x20000 - reg) {
            return Err(Error::Range);
        }
        let blocks = len / u32::from(size);
        let (block_size, count, mode) = if len.is_multiple_of(u32::from(size)) && blocks <= 511 {
            (size, blocks as u16, (1 << 27) | blocks)
        } else if len <= 512 {
            (len as u16, 1, len & 511)
        } else {
            return Err(Error::Range);
        };
        let arg = u32::from(write) << 31
            | u32::from(function) << 28
            | u32::from(increment) << 26
            | reg << 9
            | mode;
        let direction = if write {
            DataDirection::Write
        } else {
            DataDirection::Read
        };
        let transfer = DataTransfer::new(block_size, count, direction).map_err(|_| Error::Range)?;
        let command = encode_registers(53, arg, ResponseKind::R1, Some(transfer));
        r5((self.host)(command, data)?)?;
        Ok(())
    }
}
