// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! SDIO transport for the non-removable WLAN card. The host callback issues
//! one bounded command on the WLAN controller only. Command fields follow
//! NetBSD sys/dev/sdmmc/sdmmc_ioreg.h; use the existing SDHCI encoder.
use crate::command::{DataDirection, encode_registers};
use crate::{DataTransfer, EncodedCommand, ResponseKind};

pub(crate) const CHIPCOMMON_BASE: u32 = 0x1800_0000;
const CHIPCLKCSR: u32 = 0x1000e;
const CLOCK_AVAILABLE: u8 = 0xc0;

/// SDHCI Card Interrupt bit in the normal status and enable registers.
pub const CARD_INTERRUPT: u32 = 1 << 8;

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
    card_interrupt: bool,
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
            if mask == 0 {
                continue;
            }
            let active = status(source) & mask;
            if active == 0 {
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
                card_interrupt: source == Controller::Sdio && active & CARD_INTERRUPT != 0,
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

/// Kernel-side ownership for the two sources behind GIC 158. The owner
/// identity must identify a particular open, not a reusable handle number.
/// The caller holds one IRQ lock across each operation, including MMIO.
pub struct MmcOwners<T> {
    hosts: SharedHosts,
    owners: [Option<T>; 2],
    tokens: [Option<Delivery>; 2],
}

impl<T> Default for MmcOwners<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> MmcOwners<T> {
    /// Initially neither controller can signal the shared interrupt.
    pub const fn new() -> Self {
        Self {
            hosts: SharedHosts {
                line: crate::radio::SharedLine::new(),
                sequence: 0,
                pending: [None; 2],
            },
            owners: [None, None],
            tokens: [None; 2],
        }
    }

    /// The physical interrupt may be released only after both clients leave.
    pub fn empty(&self) -> bool {
        self.owners.iter().all(Option::is_none)
    }

    /// Reserve storage first. A failed radio attach never replaces the disk.
    pub fn claim(&mut self, source: Controller, owner: T) -> bool {
        if source == Controller::Sdio && self.owners[0].is_none() {
            return false;
        }
        let slot = &mut self.owners[source as usize];
        if slot.is_some() {
            return false;
        }
        *slot = Some(owner);
        true
    }

    /// Return stable references for wakeup outside the lock. Never read an
    /// unowned controller: its clock domain might be powered down.
    pub fn fire(
        &mut self,
        status: impl FnMut(Controller) -> u32,
        mut signals: impl FnMut(Controller, Option<u32>) -> u32,
        mut card_status_enable: impl FnMut(bool),
    ) -> [Option<T>; 2]
    where
        T: Clone,
    {
        let fired = self.hosts.dispatch(status, |s, v| {
            if self.owners[s as usize].is_none() {
                0
            } else {
                signals(s, v)
            }
        });
        core::array::from_fn(|i| {
            let token = fired[i]?;
            // SDHCI card interrupts are level events. Gate status detection
            // while service is deferred, as NetBSD's SDHCI handler does.
            if token.card_interrupt {
                card_status_enable(false);
            }
            self.tokens[i] = Some(token);
            self.owners[i].clone()
        })
    }

    /// Restore a source after its owner has cleared the delivered status.
    pub fn ack(
        &mut self,
        source: Controller,
        owner: &T,
        mut signals: impl FnMut(Controller, Option<u32>) -> u32,
        mut card_status_enable: impl FnMut(bool),
    ) -> bool
    where
        T: PartialEq,
    {
        let i = source as usize;
        if self.owners[i].as_ref() != Some(owner) {
            return false;
        }
        let Some(token) = self.tokens[i].take() else {
            return false;
        };
        let Some(mask) = self.hosts.complete(source, token) else {
            return false;
        };
        if token.card_interrupt {
            card_status_enable(true);
        }
        signals(source, Some(mask));
        true
    }

    /// Retire even an unresponsive source; no ACK is expected on exit.
    pub fn remove(
        &mut self,
        source: Controller,
        owner: &T,
        mut signals: impl FnMut(Controller, Option<u32>) -> u32,
    ) -> bool
    where
        T: PartialEq,
    {
        let i = source as usize;
        if self.owners[i].as_ref() != Some(owner) {
            return false;
        }
        signals(source, Some(0));
        self.hosts.retire(source);
        self.tokens[i] = None;
        self.owners[i] = None;
        true
    }
}

/// Transport and card failures. A failed operation never falls back to EMMC2.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// The next control transfer requires an updated SDPCM credit window.
    NoCredit,
    /// Host or card did not become ready.
    Timeout,
    /// R5 error, invalid RCA or malformed CIS.
    Protocol,
    /// Unsupported command or missing host clock.
    Unsupported,
    /// No safe identification divider for this clock and host version.
    Clock(u32, u16),
    /// CMD5 returned no supported voltage or fewer than two functions.
    Ocr(u32),
    /// Rejected common CIS manufacturer and product IDs.
    Manfid(u16, u16),
    /// Invalid address, function or transfer length.
    Range,
    /// Firmware identity, board data or controller RAM verification failed.
    Firmware,
    /// State could not be restored. Retire this card until platform recovery.
    RecoveryRequired,
}

/// Reset just the SDIO host for one-bit identification. No card power
/// switching here: the platform owner first verifies the firmware rail.
/// Keep status latching enabled and all interrupt signals off during PIO.
pub fn initialize_host(
    io: &mut impl FnMut(usize, Option<u32>) -> Result<u32, Error>,
    base_hz: u32,
    mut wait: impl FnMut() -> Result<(), Error>,
) -> Result<u32, Error> {
    use crate::registers::{
        CLOCK_INTERNAL_ENABLE, CLOCK_INTERNAL_STABLE, CLOCK_SD_ENABLE, Register::*,
    };
    use crate::{ClockPlan, SpecVersion, SpeedMode};
    if base_hz == 0 {
        return Err(Error::Unsupported);
    }
    let version = io(SlotInterruptStatus.offset(), None)?;
    let spec = SpecVersion::from_register((version >> 16) as u8);
    let clock = ClockPlan::for_frequency(base_hz, SpeedMode::Identification.frequency_hz(), spec)
        .map_err(|_| Error::Clock(base_hz, (version >> 16) as u16))?;
    io(NormalInterruptSignalEnable.offset(), Some(0))?;
    io(ClockControl.offset(), Some(1 << 24))?;
    while io(ClockControl.offset(), None)? & (1 << 24) != 0 {
        wait()?;
    }
    let control = u32::from(clock.control | CLOCK_INTERNAL_ENABLE) | (14 << 16);
    io(ClockControl.offset(), Some(control))?;
    while io(ClockControl.offset(), None)? & u32::from(CLOCK_INTERNAL_STABLE) == 0 {
        wait()?;
    }
    io(NormalInterruptStatus.offset(), Some(0x03ff0033))?;
    io(NormalInterruptStatusEnable.offset(), Some(0x03ff0033))?;
    io(
        ClockControl.offset(),
        Some(control | u32::from(CLOCK_SD_ENABLE)),
    )?;
    Ok(clock.actual_hz)
}

/// SDIO command polling on BCM2835 SDHCI. Use 32-bit accesses only, combining
/// transfer mode and command into one launch. The callback enforces a single
/// deadline across command, PIO and busy waits. Never clear card interrupts.
pub fn pio(
    io: &mut impl FnMut(usize, Option<u32>) -> Result<u32, Error>,
    cmd: EncodedCommand,
    data: &mut [u8],
    mut wait: impl FnMut() -> Result<(), Error>,
) -> Result<u32, Error> {
    use crate::registers::Register::*;
    let index = cmd.command >> 8;
    let size = usize::from(cmd.block_size);
    let read = cmd.argument >> 31 == 0;
    let expected = if index == 53 {
        cmd53(cmd.argument, cmd.block_size, data.len())?
    } else {
        if !data.is_empty() {
            return Err(Error::Range);
        }
        let response = match index {
            3 => ResponseKind::R6,
            5 => ResponseKind::R3,
            7 => ResponseKind::R1b,
            52 => ResponseKind::R1,
            _ => return Err(Error::Unsupported),
        };
        encode_registers(index as u8, cmd.argument, response, None)
    };
    if cmd != expected {
        return Err(Error::Protocol);
    }
    while io(PresentState.offset(), None)? & 3 != 0 {
        wait()?;
    }
    io(
        BlockSize.offset(),
        Some(u32::from(cmd.block_size) | (u32::from(cmd.block_count) << 16)),
    )?;
    io(Argument.offset(), Some(cmd.argument))?;
    io(
        TransferMode.offset(),
        Some(u32::from(cmd.transfer_mode) | (u32::from(cmd.command) << 16)),
    )?;
    let mut ready = |io: &mut dyn FnMut(usize, Option<u32>) -> Result<u32, Error>, bit| loop {
        let status = io(NormalInterruptStatus.offset(), None)?;
        if status & 0xffff8000 != 0 {
            io(NormalInterruptStatus.offset(), Some(status & 0xffff0033))?;
            return Err(if status & 0x110000 != 0 {
                Error::Timeout
            } else {
                Error::Protocol
            });
        }
        if status & bit != 0 {
            io(NormalInterruptStatus.offset(), Some(bit))?;
            return Ok(());
        }
        wait()?;
    };
    ready(io, 1)?;
    let result = io(Response0.offset(), None)?;
    if cmd.data_present() {
        // A rejected CMD53 may never produce buffer-ready or transfer-complete.
        // Keep the response error rather than waiting for unrelated data.
        r5(result)?;
        for block in data.chunks_mut(size) {
            ready(io, if read { 32 } else { 16 })?;
            for bytes in block.chunks_mut(4) {
                if read {
                    let value = io(DataPort.offset(), None)?.to_le_bytes();
                    bytes.copy_from_slice(&value[..bytes.len()]);
                } else {
                    let mut value = [0; 4];
                    value[..bytes.len()].copy_from_slice(bytes);
                    io(DataPort.offset(), Some(u32::from_le_bytes(value)))?;
                }
            }
        }
    }
    if index == 7 || cmd.data_present() {
        ready(io, 2)?;
    }
    Ok(result)
}

// NetBSD sdmmc_ioreg.h: CMD53 byte-count zero denotes 512 bytes;
// block-count zero does not describe a finite transfer.
fn cmd53(argument: u32, block_size: u16, len: usize) -> Result<EncodedCommand, Error> {
    let count = (argument & 0x1ff) as u16;
    let blocks = if argument & (1 << 27) != 0 {
        count
    } else {
        let bytes = if count == 0 { IO_BLOCK_MAX } else { count };
        if block_size != bytes {
            return Err(Error::Range);
        }
        1
    };
    if block_size > IO_BLOCK_MAX || len != usize::from(block_size) * usize::from(blocks) {
        return Err(Error::Range);
    }
    let direction = if argument >> 31 == 0 {
        DataDirection::Read
    } else {
        DataDirection::Write
    };
    let transfer = DataTransfer::new(block_size, blocks, direction).map_err(|_| Error::Range)?;
    Ok(encode_registers(
        53,
        argument,
        ResponseKind::R1,
        Some(transfer),
    ))
}

/// SDPCM v4 control transport. Register offsets and frame fields follow
/// NetBSD sys/dev/sdmmc/if_bwfm_sdio.{c,h} at 36eddebcc36c. No aggregated
/// receive or data channel is enabled by the bootstrap exchange.
pub struct Sdpcm {
    rx: u8,
    tx: u8,
    limit: u8,
}

impl Sdpcm {
    const VERSION: u32 = 4 << 16;
    /// Fetch one frame from function 2 without speculative reads. As in
    /// NetBSD bwfm_sdio_rx_frames, read the header before the rounded tail.
    /// A zero hardware header signals that there is no frame queued.
    /// A framing or transport failure requires retiring the FIFO session.
    pub fn receive_fifo<'a>(
        &mut self,
        frame: &'a mut [u8],
        mut read: impl FnMut(&mut [u8]) -> Result<(), Error>,
    ) -> Result<Option<(u8, &'a [u8])>, Error> {
        let header = frame.get_mut(..12).ok_or(Error::Range)?;
        read(header)?;
        let len = sdpcm_length(header)?;
        if len == 0 {
            return Ok(None);
        }
        let tail = frame
            .get_mut(12..len.next_multiple_of(4))
            .ok_or(Error::Range)?;
        if !tail.is_empty() {
            read(tail)?;
        }
        self.receive(&frame[..len]).map(Some)
    }

    /// Advertise the host protocol and wait for firmware after CPU release.
    /// The callback operates relative to the discovered SDIOD core. Only
    /// acknowledge the mailbox bit: simultaneous frame indications survive.
    pub fn start(
        attempts: u16,
        mut access: impl FnMut(u32, Option<u32>) -> Result<u32, Error>,
    ) -> Result<Self, Error> {
        access(0x48, Some(Self::VERSION))?;
        Self::ready(attempts, access)
    }

    fn ready(
        attempts: u16,
        mut access: impl FnMut(u32, Option<u32>) -> Result<u32, Error>,
    ) -> Result<Self, Error> {
        for _ in 0..attempts {
            if access(0x20, None)? & 0x80 == 0 {
                continue;
            }
            access(0x20, Some(0x80))?;
            let msg = access(0x4c, None)?;
            access(0x40, Some(2))?;
            if msg & 16 != 0 {
                return Err(Error::Firmware);
            }
            if msg & 8 != 0 {
                if msg & 0xff0000 != Self::VERSION {
                    return Err(Error::Firmware);
                }
                return Ok(Self {
                    rx: 0,
                    tx: 0,
                    limit: 1,
                });
            }
        }
        Err(Error::Timeout)
    }

    /// Number of transmissions currently allowed by the card.
    pub fn credits(&self) -> u8 {
        self.limit.wrapping_sub(self.tx)
    }

    /// Encode one BCDC control request. Commit its sequence only after
    /// the complete, zero-padded function 2 transfer has succeeded.
    pub fn send_control(
        &mut self,
        data: &[u8],
        scratch: &mut [u8],
        write: impl FnOnce(&[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.send(0, &[], data, scratch, write)
    }

    pub(crate) fn send(
        &mut self,
        channel: u8,
        header: &[u8],
        data: &[u8],
        scratch: &mut [u8],
        write: impl FnOnce(&[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.send_to(channel, header, data, scratch, |frame| write(frame))
    }

    fn send_to(
        &mut self,
        channel: u8,
        header: &[u8],
        data: &[u8],
        scratch: &mut [u8],
        write: impl FnOnce(&mut [u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.credits() == 0 {
            return Err(Error::NoCredit);
        }
        let len = data
            .len()
            .checked_add(12 + header.len())
            .ok_or(Error::Range)?;
        let count = u16::try_from(len).map_err(|_| Error::Range)?;
        let padded = len.next_multiple_of(if len > 512 { 512 } else { 4 });
        let frame = scratch.get_mut(..padded).ok_or(Error::Range)?;
        frame.fill(0);
        frame[..2].copy_from_slice(&count.to_le_bytes());
        frame[2..4].copy_from_slice(&(!count).to_le_bytes());
        frame[4] = self.tx;
        frame[5] = channel;
        frame[7] = 12;
        frame[12..12 + header.len()].copy_from_slice(header);
        frame[12 + header.len()..len].copy_from_slice(data);
        write(frame)?;
        self.tx = self.tx.wrapping_add(1);
        Ok(())
    }

    /// One pre-interface BCDC request. Header-only windows replenish TX
    /// independently of replies; an empty FIFO waits within the host's
    /// budget. A running interface must dispatch events and data separately.
    pub fn exchange_control(
        &mut self,
        data: &mut [u8],
        request_len: usize,
        scratch: &mut [u8],
        mut fifo: impl FnMut(bool, &mut [u8]) -> Result<(), Error>,
        mut wait: impl FnMut() -> Result<(), Error>,
    ) -> Result<usize, Error> {
        let request = data.get(..request_len).ok_or(Error::Range)?;
        let mut sent = false;
        loop {
            if !sent && self.credits() != 0 {
                self.send_to(0, &[], request, scratch, |frame| fifo(true, frame))?;
                sent = true;
            }
            match self.receive_fifo(scratch, |bytes| fifo(false, bytes))? {
                None | Some((_, [])) => wait()?,
                Some((0, reply)) if sent => {
                    data.get_mut(..reply.len())
                        .ok_or(Error::Range)?
                        .copy_from_slice(reply);
                    return Ok(reply.len());
                }
                _ => return Err(Error::Protocol),
            }
        }
    }

    /// Validate one frame before changing receive sequence or transmit
    /// credits. Control, event and data payloads retain their BCDC headers.
    /// An empty slice signals a header-only update, never a BCDC message.
    pub fn receive<'a>(&mut self, frame: &'a [u8]) -> Result<(u8, &'a [u8]), Error> {
        let [_, _, _, _, seq, flags, _, offset, _, limit, _, _, ..] = frame else {
            return Err(Error::Protocol);
        };
        let len = sdpcm_length(frame)?;
        let channel = flags & 15;
        if *seq != self.rx
            || *offset < 12
            || (len > 12 && usize::from(*offset) == len)
            || channel > 2
            || limit.wrapping_sub(self.tx) > 64
        {
            return Err(Error::Protocol);
        }
        let payload = frame
            .get(usize::from(*offset)..len)
            .ok_or(Error::Protocol)?;
        self.rx = self.rx.wrapping_add(1);
        self.limit = *limit;
        Ok((channel, payload))
    }
}

fn sdpcm_length(frame: &[u8]) -> Result<usize, Error> {
    let [a, b, c, d, ..] = frame else {
        return Err(Error::Protocol);
    };
    let len = u16::from_le_bytes([*a, *b]);
    let sum = u16::from_le_bytes([*c, *d]);
    match (len, sum) {
        (0, 0) => Ok(0),
        (12.., _) if len == !sum => Ok(usize::from(len)),
        _ => Err(Error::Protocol),
    }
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

/// Host RAM readback control for the two reference pairs. Bare-metal
/// consumers must use the complete `firmware::Package` validation path.
#[cfg(all(feature = "bwfm", not(target_os = "none")))]
pub fn download(
    package: &crate::firmware::Package<'_>,
    chip: (u32, u8),
    board: &str,
    ram_bytes: u32,
    code: &[u8],
    calibration: &[u8],
    backplane: impl FnMut(u32, bool, &mut [u8]) -> Result<(), Error>,
) -> Result<u32, Error> {
    use sha2::{Digest, Sha256};
    // NetBSD 36eddebcc36c, external/broadcom/bwfm/dist (RAM test fixture).
    const NETBSD_CODE: [u8; 32] = [
        213, 131, 165, 160, 225, 229, 35, 219, 162, 79, 7, 119, 29, 153, 221, 40, 29, 84, 13, 54,
        117, 197, 211, 188, 217, 185, 145, 198, 233, 127, 167, 69,
    ];
    const NETBSD_NVRAM: [u8; 32] = [
        217, 10, 197, 124, 240, 30, 147, 52, 239, 27, 206, 48, 242, 203, 0, 70, 12, 233, 16, 216,
        65, 127, 247, 186, 108, 250, 70, 2, 18, 189, 117, 115,
    ];
    let files = crate::radio::wifi_firmware(chip.0, chip.1, board).ok_or(Error::Firmware)?;
    if !package.pair_matches(&files, code, calibration)
        && (Sha256::digest(code)[..] != NETBSD_CODE
            || Sha256::digest(calibration)[..] != NETBSD_NVRAM)
    {
        return Err(Error::Firmware);
    }
    stage(ram_bytes, code, calibration, backplane)
}

#[cfg(feature = "bwfm")]
pub(crate) fn stage(
    ram_bytes: u32,
    code: &[u8],
    calibration: &[u8],
    mut backplane: impl FnMut(u32, bool, &mut [u8]) -> Result<(), Error>,
) -> Result<u32, Error> {
    const BASE: u32 = 0x198000;
    let mut scratch = [0; 2048];
    let nvram = pack_nvram(calibration, &mut scratch)?;
    if !ram_bytes.is_multiple_of(4)
        || ram_bytes > crate::chip::MAX_TCM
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

mod link;
mod netbsd;
pub use link::{BusTiming, Sdhci};
pub use netbsd::{NetbsdCard, NetbsdSession};

const IO_BLOCK_MAX: u16 = 512;

// NetBSD sdmmc_ioreg.h and sdmmc_cis.c.
const FBR_SIZE: u32 = 0x100;
const CIS_POINTER: u32 = 0x09;
const CIS_START: u32 = 0x1000;
const CIS_END: u32 = CIS_START + 0x17000;
const CIS_NULL: u8 = 0;
const CIS_END_TUPLE: u8 = 0xff;
const CIS_MANFID: u8 = 0x20;

/// One function's CIS in function 0 address space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FunctionCis {
    start: u32,
    end: u32,
    /// Manufacturer and product from this CIS, if it supplies MANFID.
    pub manfid: Option<(u16, u16)>,
}

impl FunctionCis {
    /// Extent of the tuple chain, including the END byte. Read it via CMD52
    /// on function 0 if the consumer needs tuples beyond MANFID.
    pub fn range(&self) -> core::ops::Range<u32> {
        self.start..self.end
    }
}

/// SDIO data used to construct NetBSD's per-function attach arguments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FunctionInfo {
    /// Function number. Zero is the common function.
    pub number: u8,
    /// Basic or extended SDIO interface code (zero for the common function).
    pub interface: u8,
    /// This function's own information structure.
    pub cis: FunctionCis,
}

/// Complete inventory read by one SDIO owner before attaching clients.
#[derive(Debug)]
pub struct FunctionInventory {
    functions: [FunctionInfo; 8],
    count: u8,
}

impl FunctionInventory {
    /// Common function followed by every OCR-advertised I/O function.
    pub fn functions(&self) -> &[FunctionInfo] {
        &self.functions[..=usize::from(self.count)]
    }
}

/// Issue SDIO commands on one exclusively owned bus.
pub trait CommandHost {
    /// Submit the encoded command and its exact data buffer.
    fn issue(&mut self, command: EncodedCommand, data: &mut [u8]) -> Result<u32, Error>;

    /// Enable or disable the SDHCI card-interrupt status and signal bits.
    fn set_card_interrupt(&mut self, enable: bool) -> Result<(), Error> {
        let _ = enable;
        Err(Error::Unsupported)
    }
}

impl<F: FnMut(EncodedCommand, &mut [u8]) -> Result<u32, Error>> CommandHost for F {
    fn issue(&mut self, command: EncodedCommand, data: &mut [u8]) -> Result<u32, Error> {
        self(command, data)
    }
}

/// Selected SDIO card and the state owned for each claimed function.
pub struct Card<'a, H> {
    host: &'a mut H,
    product: u16,
    functions: u8,
    rca: u16,
    common_cis: u32,
    configured: [Option<FunctionState>; 8],
    retired: bool,
}

#[derive(Clone, Copy)]
struct FunctionState {
    size: u16,
    previous_block: [u8; 2],
    previous_enabled: Option<bool>,
    enabled: bool,
}

fn r5(value: u32) -> Result<u8, Error> {
    if value & 0xcb00 != 0 {
        return Err(Error::Protocol);
    }
    Ok(value.to_le_bytes()[0])
}

// NetBSD sdmmc_cis.c, decode_funce_common. Values are in tenths of a unit.
pub(crate) fn cis_transfer_hz(code: u8) -> Result<u32, Error> {
    const VALUES: [u32; 16] = [
        0, 10, 12, 13, 15, 20, 25, 30, 35, 40, 45, 50, 55, 60, 70, 80,
    ];
    const UNITS: [u32; 4] = [10_000, 100_000, 1_000_000, 10_000_000];
    let value = VALUES.get(usize::from(code >> 3)).ok_or(Error::Protocol)?;
    let unit = UNITS.get(usize::from(code & 7)).ok_or(Error::Protocol)?;
    if *value == 0 {
        return Err(Error::Protocol);
    }
    Ok(value * unit)
}

impl<'a, H: FnMut(EncodedCommand, &mut [u8]) -> Result<u32, Error>> Card<'a, H> {
    /// Query voltage, negotiate IO readiness, select RCA and read the common
    /// CIS MANFID. R4 uses R3's SDHCI flags; R5 uses R1's flags.
    pub fn probe(host: &'a mut H, attempts: u16) -> Result<Self, Error> {
        Self::probe_host(host, attempts)
    }
}

impl<'a, H: CommandHost> Card<'a, H> {
    /// Probe through a host that also owns register-level transport state
    /// such as card-interrupt enable bits.
    pub fn probe_host(host: &'a mut H, attempts: u16) -> Result<Self, Error> {
        let mut issue = |index, arg, response| {
            host.issue(encode_registers(index, arg, response, None), &mut [])
        };
        let ocr = issue(5, 0, ResponseKind::R3)?;
        let voltage = ocr & 0x00ff_8000;
        let functions = ((ocr >> 28) & 7) as u8;
        if voltage == 0 || functions < 2 {
            return Err(Error::Ocr(ocr));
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
            rca: (rca >> 16) as u16,
            product: 0,
            common_cis: 0,
            configured: [None; 8],
            retired: false,
        };
        card.common_cis = card.cis_pointer(0)?;
        if card.common_cis == 0 {
            return Err(Error::Protocol);
        }
        let ptr = card.common_tuple(CIS_MANFID, 4)?;
        let (vendor, product) = card.read_manfid(ptr)?;
        // NetBSD sdmmcdevs / if_bwfm_sdio.c: BCM4345, BCM43430,
        // BCM43455. The CIS permits identification only. Firmware
        // still requires a matching ChipCommon revision and board.
        if vendor != 0x02d0 || !matches!(product, 0x4345 | 0xa9a6 | 0xa9bf) {
            return Err(Error::Manfid(vendor, product));
        }
        card.product = product;
        Ok(card)
    }

    fn common_tuple(&mut self, kind: u8, min_size: u32) -> Result<u32, Error> {
        let mut ptr = self.common_cis;
        for _ in 0..128 {
            let (code, body) = self.next_cis_tuple(&mut ptr, 0x20000)?;
            if code == CIS_END_TUPLE {
                break;
            }
            if code == kind && body.end - body.start >= min_size {
                return Ok(body.start);
            }
        }
        Err(Error::Protocol)
    }

    fn cis_pointer(&mut self, function: u8) -> Result<u32, Error> {
        let register = u32::from(function) * FBR_SIZE + CIS_POINTER;
        let mut bytes = [0; 4];
        for (reg, byte) in (register..).zip(&mut bytes[..3]) {
            *byte = self.direct(0, reg, None)?;
        }
        Ok(u32::from_le_bytes(bytes))
    }

    fn next_cis_tuple(
        &mut self,
        ptr: &mut u32,
        limit: u32,
    ) -> Result<(u8, core::ops::Range<u32>), Error> {
        if *ptr >= limit {
            return Err(Error::Protocol);
        }
        let code = self.direct(0, *ptr, None)?;
        *ptr += 1;
        if matches!(code, CIS_NULL | CIS_END_TUPLE) {
            return Ok((code, *ptr..*ptr));
        }
        if *ptr >= limit {
            return Err(Error::Protocol);
        }
        let size = u32::from(self.direct(0, *ptr, None)?);
        let start = *ptr + 1;
        let end = start + size;
        if end > limit {
            return Err(Error::Protocol);
        }
        *ptr = end;
        Ok((code, start..end))
    }

    fn read_manfid(&mut self, ptr: u32) -> Result<(u16, u16), Error> {
        let mut read = |offset| self.direct(0, ptr + offset, None);
        let vendor = u16::from_le_bytes([read(0)?, read(1)?]);
        let product = u16::from_le_bytes([read(2)?, read(3)?]);
        Ok((vendor, product))
    }

    /// Number of I/O functions reported by CMD5, excluding function 0.
    pub fn function_count(&self) -> u8 {
        self.functions
    }

    /// Read FBR interfaces and each function's own CIS without enabling I/O.
    /// Return the complete inventory only after all register reads and tuple
    /// bounds needed for attachment have been verified.
    pub fn inventory(&mut self) -> Result<FunctionInventory, Error> {
        let mut functions = [FunctionInfo::default(); 8];
        for number in 0..=self.function_count() {
            let (interface, start) = if number == 0 {
                (0, self.common_cis)
            } else {
                let fbr = u32::from(number) * FBR_SIZE;
                let mut interface = self.direct(0, fbr, None)? & 0x0f;
                if interface == 0x0f {
                    interface = self.direct(0, fbr + 1, None)?;
                }
                (interface, self.cis_pointer(number)?)
            };
            // Same initial CIS pointer range as NetBSD's sdmmc_read_cis.
            if !(CIS_START..CIS_END - 16).contains(&start) {
                return Err(Error::Protocol);
            }
            let mut end = start;
            let mut manfid = None;
            loop {
                let (code, body) = self.next_cis_tuple(&mut end, CIS_END)?;
                match code {
                    CIS_END_TUPLE => break,
                    CIS_NULL => {}
                    CIS_MANFID if body.end - body.start >= 4 => {
                        manfid = Some(self.read_manfid(body.start)?);
                    }
                    _ if body.is_empty() || code == CIS_MANFID => return Err(Error::Protocol),
                    _ => {}
                }
            }
            functions[usize::from(number)] = FunctionInfo {
                number,
                interface,
                cis: FunctionCis { start, end, manfid },
            };
        }
        Ok(FunctionInventory {
            functions,
            count: self.function_count(),
        })
    }

    /// SDIO product ID, independent of the chip revision read on the backplane.
    pub fn product(&self) -> u16 {
        self.product
    }

    /// Identify ChipCommon using the low-power backplane clock (ALP).
    /// The caller delays in microseconds under the same deadline as PIO.
    pub fn bwfm_chip(
        &mut self,
        delay_us: impl FnMut(u32) -> Result<(), Error>,
    ) -> Result<(u32, u8), Error> {
        self.with_alp(delay_us, |card, _| {
            let mut bytes = [0; 4];
            card.backplane(CHIPCOMMON_BASE, false, &mut bytes)?;
            Ok((u32::from_le_bytes(bytes) & 0xffff, bytes[2] & 0xf))
        })
    }

    /// Stage authenticated firmware on this card, leaving CR4 halted. The
    /// host bounds every CMD52/53 and delay under the same deadline.
    #[cfg(feature = "bwfm")]
    pub fn stage_wifi<'b>(
        &mut self,
        image: crate::firmware::Wifi<'b>,
        mut check: impl FnMut() -> Result<(), Error>,
        delay_us: impl FnMut(u32) -> Result<(), Error>,
    ) -> Result<(crate::firmware::Staged<'b>, u32), Error> {
        check()?;
        self.with_alp(delay_us, |card, delay| {
            image.stage_on_bus(check, delay, |addr, write, data| {
                card.backplane(addr, write, data)
            })
        })
    }

    /// Upload and start an authenticated controller on the exclusive bus.
    /// The platform owner establishes regulatory restrictions and reset
    /// authority before calling this. The PHY stays under firmware control;
    /// this path loads the authenticated CLM before returning the control
    /// session. It does not configure a country or publish an interface.
    /// The attach phase programs both block sizes, enables function 1
    /// and holds function 2 disabled until the firmware mailbox is ready.
    /// Retire the card on any failure once reset or upload has begun.
    #[cfg(feature = "bwfm")]
    pub fn boot_wifi(
        &mut self,
        image: crate::firmware::Wifi<'_>,
        attempts: u16,
        mut check: impl FnMut() -> Result<(), Error>,
        mut delay_us: impl FnMut(u32) -> Result<(), Error>,
    ) -> Result<(Sdpcm, crate::bcdc::Control), Error> {
        check()?;
        self.active_block_size(1)?;
        let data = self.function_state(2)?;
        if attempts == 0 || data.enabled || data.previous_enabled.is_none() {
            return Err(Error::Range);
        }
        let (staged, sdiod) = self.with_alp(&mut delay_us, |card, delay| {
            let (staged, cores) = image.prepare(&mut check, &mut *delay, |addr, write, data| {
                card.backplane(addr, write, data)
            })?;
            cores
                .activate(
                    staged.vector(),
                    |addr, value| {
                        check()?;
                        card.register(addr, value)
                    },
                    delay,
                )
                .map_err(|_| Error::RecoveryRequired)?;
            Ok((staged, cores.sdio.base))
        })?;
        let ready = (|| {
            // if_bwfm_sdio.c waits after release before requesting HT.
            delay_us(1000 * 1000)?;
            check()?;
            let clock = self.direct(1, CHIPCLKCSR, None)? & !CLOCK_AVAILABLE;
            const REQUEST_HT: u8 = 0x10;
            const FORCE_HT: u8 = 0x02;
            const HT_POLL_DELAY_US: u32 = 100_000;
            self.direct(1, CHIPCLKCSR, Some(clock | REQUEST_HT))?;
            for _ in 0..attempts {
                check()?;
                if self.direct(1, CHIPCLKCSR, None)? & CLOCK_AVAILABLE == CLOCK_AVAILABLE {
                    self.direct(1, CHIPCLKCSR, Some(clock | REQUEST_HT | FORCE_HT))?;
                    self.register(sdiod + 0x48, Some(Sdpcm::VERSION))?;
                    self.enable_function(2, attempts)?;
                    self.register(sdiod + 0x24, Some(0xf0 | (1 << 29)))?;
                    self.direct(1, 0x10008, Some(8))?;
                    let mut bus = Sdpcm::ready(attempts, |offset, value| {
                        check()?;
                        let result = self.register(sdiod + offset, value)?;
                        check()?;
                        Ok(result)
                    })?;
                    self.direct(1, CHIPCLKCSR, Some(clock | REQUEST_HT))?;
                    check()?;
                    let mut wire = [0; 1536];
                    let mut control = crate::bcdc::Control::default();
                    staged.load_clm(
                        &mut control,
                        &mut [0; 1436],
                        || Ok(()),
                        |data, len| {
                            bus.exchange_control(
                                data,
                                len,
                                &mut wire,
                                |write, frame| {
                                    check()?;
                                    self.frame_fifo(write, frame)?;
                                    check()
                                },
                                || delay_us(HT_POLL_DELAY_US),
                            )
                        },
                    )?;
                    return Ok((bus, control));
                }
                delay_us(HT_POLL_DELAY_US)?;
            }
            Err(Error::Timeout)
        })();
        if ready.is_err() {
            return self.retire();
        }
        ready
    }

    #[cfg(feature = "bwfm")]
    fn register(&mut self, addr: u32, value: Option<u32>) -> Result<u32, Error> {
        let mut bytes = value.unwrap_or_default().to_le_bytes();
        self.backplane(addr, value.is_some(), &mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    pub(crate) fn with_alp<T, D: FnMut(u32) -> Result<(), Error>>(
        &mut self,
        mut delay_us: D,
        run: impl FnOnce(&mut Self, D) -> Result<T, Error>,
    ) -> Result<T, Error> {
        // NetBSD bwfm_sdio_buscore_prepare, bwfmreg.h. Only request the
        // clock for this read. Leave bus pulls and firmware state alone.
        const REQUEST_ALP: u8 = 0x20 | 0x08;
        const FORCE_ALP: u8 = 0x20 | 0x01;
        self.active_block_size(1)?;
        let prior = self.direct(1, CHIPCLKCSR, None)? & !CLOCK_AVAILABLE;
        let result = (|| {
            self.direct(1, CHIPCLKCSR, Some(REQUEST_ALP))?;
            for _ in 0..1000 {
                let csr = self.direct(1, CHIPCLKCSR, None)?;
                if csr & !CLOCK_AVAILABLE != REQUEST_ALP {
                    return Err(Error::Protocol);
                }
                if csr & CLOCK_AVAILABLE != 0 {
                    self.direct(1, CHIPCLKCSR, Some(FORCE_ALP))?;
                    delay_us(65)?;
                    return run(self, delay_us);
                }
            }
            Err(Error::Timeout)
        })();
        // A missing completion does not prove that the request was ignored.
        // Restore even on the first write error, under the same host deadline.
        if self.direct(1, CHIPCLKCSR, Some(prior)).is_err()
            || self
                .direct(1, CHIPCLKCSR, None)
                .map(|v| v & !CLOCK_AVAILABLE)
                != Ok(prior)
            || matches!(result, Err(Error::RecoveryRequired))
        {
            return self.retire();
        }
        result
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
        self.active_block_size(1)?;
        if length == 0 || (address | length) & 3 != 0 || address.checked_add(length - 1).is_none() {
            return Err(Error::Range);
        }
        while !data.is_empty() {
            let offset = address & 0x7fff;
            self.select_window(address)?;
            let size = data.len().min(0x8000 - offset as usize);
            let (page, rest) = data.split_at_mut(size);
            self.transfer(1, offset | 0x8000, true, write, page)?;
            data = rest;
            if !data.is_empty() {
                address += size as u32;
            }
        }
        Ok(())
    }

    fn select_window(&mut self, address: u32) -> Result<(), Error> {
        let [_, low, mid, high] = (address & !0x7fff).to_le_bytes();
        for (reg, value) in [(0x1000a, low), (0x1000b, mid), (0x1000c, high)] {
            self.direct(1, reg, Some(value))?;
        }
        Ok(())
    }

    /// Function 2 frame FIFO, following NetBSD bwfm_sdio_frame_read_write.
    /// Reads keep the address fixed. Writes increment within one padded
    /// SDPCM frame. After a lost completion the FIFO cannot safely retry.
    pub fn frame_fifo(&mut self, write: bool, frame: &mut [u8]) -> Result<(), Error> {
        const FIFO: u32 = 0x8000;
        const FUNC: u8 = 2;
        let block = usize::from(self.active_block_size(FUNC)?);
        if frame.is_empty()
            || !frame.len().is_multiple_of(4)
            || frame.len() > u16::MAX as usize + 1
            || (write && frame.len() > 512 && !frame.len().is_multiple_of(block))
        {
            return Err(Error::Range);
        }
        self.select_window(CHIPCOMMON_BASE)?;
        if self.transfer(FUNC, FIFO, write, write, frame).is_err() {
            return self.retire();
        }
        Ok(())
    }

    /// CMD52 register read or write.
    pub fn direct(&mut self, function: u8, reg: u32, write: Option<u8>) -> Result<u8, Error> {
        if self.retired {
            return Err(Error::RecoveryRequired);
        }
        if function > self.functions || reg >= 0x20000 {
            return Err(Error::Range);
        }
        let arg = u32::from(function) << 28
            | reg << 9
            | write.map_or(0, |byte| 1 << 31 | u32::from(byte));
        r5(self
            .host
            .issue(encode_registers(52, arg, ResponseKind::R1, None), &mut [])?)
    }

    fn retire<T>(&mut self) -> Result<T, Error> {
        self.retired = true;
        Err(Error::RecoveryRequired)
    }

    fn function_state(&self, function: u8) -> Result<FunctionState, Error> {
        if self.retired {
            return Err(Error::RecoveryRequired);
        }
        self.configured
            .get(usize::from(function))
            .copied()
            .flatten()
            .ok_or(Error::Range)
    }

    fn active_block_size(&self, function: u8) -> Result<u16, Error> {
        let state = self.function_state(function)?;
        if !state.enabled {
            return Err(Error::Range);
        }
        Ok(state.size)
    }

    /// Program FBR block size without changing IOEx. Claim each function
    /// once; its original block length is restored on `release`.
    pub fn set_block_size(&mut self, function: u8, size: u16) -> Result<(), Error> {
        if self.retired {
            return Err(Error::RecoveryRequired);
        }
        if function == 0
            || function > self.functions
            || !(1..=IO_BLOCK_MAX).contains(&size)
            || self.configured[usize::from(function)].is_some()
        {
            return Err(Error::Range);
        }
        let base = Self::block_register(function);
        let previous_block = [self.direct(0, base, None)?, self.direct(0, base + 1, None)?];
        let [lo, hi] = size.to_le_bytes();
        if let Err(error) = self
            .direct(0, base, Some(lo))
            .and_then(|_| self.direct(0, base + 1, Some(hi)))
        {
            // A lost completion may follow an accepted CMD52 write.
            if self.restore_block(function, previous_block).is_err() {
                return self.retire();
            }
            return Err(error);
        }
        self.configured[usize::from(function)] = Some(FunctionState {
            size,
            previous_block,
            previous_enabled: None,
            enabled: false,
        });
        Ok(())
    }

    /// Set only this function's IOEx bit and wait for IO_READY. If the
    /// request fails, retain the configured FBR and restore the old bit.
    pub fn enable_function(&mut self, function: u8, attempts: u16) -> Result<(), Error> {
        self.change_io(function, Some(attempts))
    }

    /// Hold a configured function disabled without releasing its FBR.
    pub fn disable_function(&mut self, function: u8) -> Result<(), Error> {
        self.change_io(function, None)
    }

    fn change_io(&mut self, function: u8, ready_attempts: Option<u16>) -> Result<(), Error> {
        let mut state = self.function_state(function)?;
        let mask = 1 << function;
        let current = self.direct(0, 2, None)?;
        let previous_enabled = current & mask != 0;
        let enabled = ready_attempts.is_some();
        let result = (|| {
            self.write_ioex(current, mask, enabled)?;
            if let Some(attempts) = ready_attempts {
                for _ in 0..attempts {
                    if self.direct(0, 3, None)? & mask != 0 {
                        return Ok(());
                    }
                }
                return Err(Error::Timeout);
            }
            self.verify_ioex(mask, enabled)
        })();
        if let Err(error) = result {
            if self.restore_ioex(mask, previous_enabled).is_err() {
                return self.retire();
            }
            return Err(error);
        }
        state.previous_enabled.get_or_insert(previous_enabled);
        state.enabled = enabled;
        self.configured[usize::from(function)] = Some(state);
        Ok(())
    }

    /// Configure and enable a single function as one operation. Used by
    /// identification and callers which do not need the split attach order.
    pub fn enable(&mut self, function: u8, size: u16, attempts: u16) -> Result<(), Error> {
        self.set_block_size(function, size)?;
        if let Err(error) = self.enable_function(function, attempts) {
            self.release(function)?;
            return Err(error);
        }
        Ok(())
    }

    /// Finish a function session, including an identification-only probe.
    /// Restore the original block length and, if claimed, the original
    /// IOEx bit. A failed restoration prevents further use of the card.
    pub fn release(&mut self, function: u8) -> Result<(), Error> {
        let state = self.function_state(function)?;
        let restore = (|| -> Result<(), Error> {
            let mask = 1 << function;
            if state.previous_enabled == Some(false) {
                self.restore_ioex(mask, false)?;
            }
            self.restore_block(function, state.previous_block)?;
            if state.previous_enabled == Some(true) {
                self.restore_ioex(mask, true)?;
            }
            Ok(())
        })();
        if restore.is_err() {
            return self.retire();
        }
        self.configured[usize::from(function)] = None;
        Ok(())
    }

    fn block_register(function: u8) -> u32 {
        // NetBSD sdmmc_ioreg.h: SD_IO_FBR(function) + SD_IO_FBR_BLOCKLEN.
        u32::from(function) * FBR_SIZE + 16
    }

    fn restore_block(&mut self, function: u8, block: [u8; 2]) -> Result<(), Error> {
        for (reg, byte) in (Self::block_register(function)..).zip(block) {
            if self.direct(0, reg, None)? != byte {
                self.direct(0, reg, Some(byte))?;
                if self.direct(0, reg, None)? != byte {
                    return Err(Error::Protocol);
                }
            }
        }
        Ok(())
    }

    fn write_ioex(&mut self, current: u8, mask: u8, enabled: bool) -> Result<(), Error> {
        let next = if enabled {
            current | mask
        } else {
            current & !mask
        };
        if next != current {
            self.direct(0, 2, Some(next))?;
        }
        Ok(())
    }

    fn verify_ioex(&mut self, mask: u8, enabled: bool) -> Result<(), Error> {
        if (self.direct(0, 2, None)? & mask != 0) != enabled {
            return Err(Error::Protocol);
        }
        Ok(())
    }

    fn restore_ioex(&mut self, mask: u8, enabled: bool) -> Result<(), Error> {
        let current = self.direct(0, 2, None)?;
        self.write_ioex(current, mask, enabled)?;
        self.verify_ioex(mask, enabled)
    }

    /// Transfer an exact SDMMC region or a fixed-address stream. Follow
    /// NetBSD sdmmc_io_{read,write}_{region,multi}_1: send full blocks first
    /// and one byte-mode tail. Stop at the first failed command; a stream
    /// caller must discard its transaction if any data could have moved.
    pub fn transfer(
        &mut self,
        function: u8,
        mut reg: u32,
        increment: bool,
        write: bool,
        data: &mut [u8],
    ) -> Result<(), Error> {
        let size = self.active_block_size(function)?;
        let len = u32::try_from(data.len()).map_err(|_| Error::Range)?;
        if len == 0 || reg >= 0x20000 || (increment && len > 0x20000 - reg) {
            return Err(Error::Range);
        }
        // NetBSD sdmmc_ioreg.h: SD_ARG_CMD53_LENGTH_MAX for region/multi
        // operations. This is the donor's limit, not the 9-bit wire mask.
        const MAX_BLOCKS: usize = 64;
        let flags = u32::from(write) << 31 | u32::from(function) << 28 | u32::from(increment) << 26;
        let direction = if write {
            DataDirection::Write
        } else {
            DataDirection::Read
        };
        let block = usize::from(size);
        let (full, tail) = data.split_at_mut(data.len() / block * block);
        for chunk in full
            .chunks_mut(block * MAX_BLOCKS)
            .chain(tail.chunks_mut(block))
        {
            let (block_size, count, mode) = if chunk.len() < block {
                (chunk.len() as u16, 1, chunk.len() as u32)
            } else {
                let count = (chunk.len() / block) as u16;
                (size, count, (1 << 27) | u32::from(count))
            };
            let arg = flags | reg << 9 | mode;
            let transfer =
                DataTransfer::new(block_size, count, direction).map_err(|_| Error::Range)?;
            let command = encode_registers(53, arg, ResponseKind::R1, Some(transfer));
            r5(self.host.issue(command, chunk)?)?;
            if increment {
                reg += chunk.len() as u32;
            }
        }
        Ok(())
    }
}
