// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! VirtIO entropy device over the modern MMIO transport.
//!
//! The device protocol follows FreeBSD `sys/dev/virtio/random/virtio_random.c`
//! (`vtrnd_attach`, `vtrnd_alloc_virtqueue`, `vtrnd_enqueue`, `vtrnd_harvest`, `vtrnd_read`) and
//! the modern transport in FreeBSD `sys/dev/virtio/mmio/virtio_mmio.c`
//! (`vtmmio_probe`, `vtmmio_negotiate_features`, `vtmmio_finalize_features`,
//! `vtmmio_set_virtqueue`), both BSD-2-Clause. The register map is the virtio 1.0 MMIO layout.
//!
//! This module is the transport state machine only: it owns one split virtqueue, one writable
//! descriptor and the used-ring poll. The caller maps the device window and provides the queue
//! memory through [`Device`], so the same logic runs under the host tests and in the kernel.
//! Unlike FreeBSD's interrupt-driven harvest, the boot seed is collected synchronously with a
//! caller-supplied deadline; a missing or failed device installs no seed and the caller keeps
//! the pool fail-closed.

#![allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]

/// `MagicValue` in native register order ("virt" little-endian).
pub const MAGIC: u32 = 0x7472_6976;
/// The modern virtio-mmio transport version.
pub const VERSION: u32 = 2;
/// Virtio device type for an entropy source (`VIRTIO_ID_ENTROPY`).
pub const DEVICE_ID: u32 = 4;

/// `MagicValue` register.
pub const MAGIC_VALUE: usize = 0x000;
/// `Version` register.
pub const VERSION_REG: usize = 0x004;
/// `DeviceID` register.
pub const DEVICE_ID_REG: usize = 0x008;
/// `DeviceFeatures` register.
pub const DEVICE_FEATURES: usize = 0x010;
/// `DeviceFeaturesSel` register.
pub const DEVICE_FEATURES_SEL: usize = 0x014;
/// `DriverFeatures` register.
pub const DRIVER_FEATURES: usize = 0x020;
/// `DriverFeaturesSel` register.
pub const DRIVER_FEATURES_SEL: usize = 0x024;
/// `QueueSel` register.
pub const QUEUE_SEL: usize = 0x030;
/// `QueueNumMax` register.
pub const QUEUE_NUM_MAX: usize = 0x034;
/// `QueueNum` register.
pub const QUEUE_NUM: usize = 0x038;
/// `QueueReady` register.
pub const QUEUE_READY: usize = 0x044;
/// `QueueNotify` register.
pub const QUEUE_NOTIFY: usize = 0x050;
/// `InterruptStatus` register.
pub const INTERRUPT_STATUS: usize = 0x060;
/// `InterruptACK` register.
pub const INTERRUPT_ACK: usize = 0x064;
/// `Status` register.
pub const STATUS: usize = 0x070;
/// `QueueDescLow` register.
pub const QUEUE_DESC_LOW: usize = 0x080;
/// `QueueDescHigh` register.
pub const QUEUE_DESC_HIGH: usize = 0x084;
/// `QueueAvailLow` register.
pub const QUEUE_AVAIL_LOW: usize = 0x090;
/// `QueueAvailHigh` register.
pub const QUEUE_AVAIL_HIGH: usize = 0x094;
/// `QueueUsedLow` register.
pub const QUEUE_USED_LOW: usize = 0x0a0;
/// `QueueUsedHigh` register.
pub const QUEUE_USED_HIGH: usize = 0x0a4;

/// `Status` acknowledge bit.
pub const STATUS_ACKNOWLEDGE: u32 = 1;
/// `Status` driver bit.
pub const STATUS_DRIVER: u32 = 2;
/// `Status` driver-ok bit.
pub const STATUS_DRIVER_OK: u32 = 4;
/// `Status` features-ok bit.
pub const STATUS_FEATURES_OK: u32 = 8;
/// `Status` needs-reset bit.
pub const STATUS_NEEDS_RESET: u32 = 64;
/// `Status` failed bit.
pub const STATUS_FAILED: u32 = 128;

/// `VIRTIO_F_VERSION_1`, feature bit 32: page 1, bit 0.
pub const FEATURE_VERSION_1: u32 = 1;
/// The feature page that carries [`FEATURE_VERSION_1`].
pub const FEATURE_PAGE_VERSION: u32 = 1;

/// `VRING_DESC_F_WRITE`: the device writes into the descriptor buffer.
pub const VRING_DESC_F_WRITE: u16 = 2;

/// Split virtqueue size used for the single request.
pub const QUEUE_SIZE: u16 = 8;
/// Descriptor entry size.
pub const DESC_SIZE: usize = 16;
/// One descriptor address, length, flags and next index.
pub const DESC_TABLE: usize = 0;
/// Avail ring start: descriptor table end.
pub const AVAIL_RING: usize = DESC_SIZE * QUEUE_SIZE as usize;
/// Used ring start, four-byte aligned after the avail ring (`6 + 2 * QUEUE_SIZE` bytes).
pub const USED_RING: usize = (AVAIL_RING + 6 + 2 * QUEUE_SIZE as usize + 3) & !3;
/// Device data buffer start, on its own page.
pub const DATA_OFFSET: usize = 4096;
/// Bytes requested from the device per request.
pub const DATA_LEN: usize = 64;
/// Queue window size: queue page plus data page.
pub const REGION_SIZE: usize = 8192;

const _: () = {
    assert!(USED_RING + 6 + 8 * QUEUE_SIZE as usize <= DATA_OFFSET);
    assert!(DATA_OFFSET + DATA_LEN <= REGION_SIZE);
    assert!(DESC_SIZE * QUEUE_SIZE as usize == AVAIL_RING);
};

/// Why a transport operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// A register or queue-memory access failed.
    Io,
    /// The transport is not a modern virtio entropy device.
    Identity,
    /// The device rejected a required feature or the queue size.
    Unsupported,
    /// The device reported a failed or needs-reset status.
    DeviceFault,
    /// The used ring did not advance before the caller's deadline.
    Timeout,
    /// The device wrote fewer bytes than the caller needs.
    ShortRead,
    /// The caller asked for more than [`DATA_LEN`] bytes.
    BufferTooLarge,
    /// The transport already failed and will not be reused.
    Unhealthy,
}

/// The identity registers of one virtio-mmio slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    /// `MagicValue`.
    pub magic: u32,
    /// Transport version.
    pub version: u32,
    /// Virtio device type; zero means an empty slot.
    pub device_id: u32,
}

impl Identity {
    /// True when this slot carries the modern virtio entropy device.
    #[must_use]
    pub const fn is_entropy(self) -> bool {
        self.magic == MAGIC && self.version == VERSION && self.device_id == DEVICE_ID
    }
}

/// Physical addresses of the four parts of the queue region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueAddresses {
    /// Descriptor table.
    pub desc: u64,
    /// Avail ring.
    pub avail: u64,
    /// Used ring.
    pub used: u64,
    /// Device output buffer.
    pub data: u64,
}

impl QueueAddresses {
    /// Derive the four addresses from the region's physical base.
    #[must_use]
    pub const fn from_base(base: u64) -> Self {
        Self {
            desc: base,
            avail: base + AVAIL_RING as u64,
            used: base + USED_RING as u64,
            data: base + DATA_OFFSET as u64,
        }
    }
}

/// The transport's view of one device: MMIO registers and the queue memory region.
///
/// Register offsets are relative to the slot's 0x200-byte window; queue offsets are relative to
/// the queue region described by [`QueueAddresses`]. The kernel adapter maps both to volatile
/// accesses; the host tests use a fake.
pub trait Device {
    /// Read one 32-bit register.
    fn read_reg(&mut self, offset: usize) -> Result<u32, Error>;
    /// Write one 32-bit register.
    fn write_reg(&mut self, offset: usize, value: u32) -> Result<(), Error>;
    /// Read one 16-bit queue word.
    fn read_u16(&mut self, offset: usize) -> Result<u16, Error>;
    /// Write one 16-bit queue word.
    fn write_u16(&mut self, offset: usize, value: u16) -> Result<(), Error>;
    /// Read one 32-bit queue word.
    fn read_u32(&mut self, offset: usize) -> Result<u32, Error>;
    /// Write one 32-bit queue word.
    fn write_u32(&mut self, offset: usize, value: u32) -> Result<(), Error>;
    /// Write one 64-bit queue word.
    fn write_u64(&mut self, offset: usize, value: u64) -> Result<(), Error>;
    /// Copy device output bytes out of the queue region.
    fn read_bytes(&mut self, offset: usize, out: &mut [u8]) -> Result<(), Error>;
    /// Order queue writes before the device notification and device writes before the read.
    fn barrier(&mut self);
    /// Monotonic tick used only to enforce the caller's deadline.
    fn now(&mut self) -> u64;
}

/// One modern virtio-mmio entropy transport with one outstanding request.
pub struct VirtioRng<D: Device> {
    device: D,
    addresses: QueueAddresses,
    avail_index: u16,
    used_index: u16,
    healthy: bool,
}

impl<D: Device> VirtioRng<D> {
    /// Create an uninitialised transport over `device` and its queue region.
    #[must_use]
    pub const fn new(device: D, addresses: QueueAddresses) -> Self {
        Self {
            device,
            addresses,
            avail_index: 0,
            used_index: 0,
            healthy: true,
        }
    }

    /// Reset the device and complete the modern feature/queue handshake.
    ///
    /// The sequence is FreeBSD `vtmmio_reset`, `vtmmio_negotiate_features`,
    /// `vtmmio_finalize_features` and `vtmmio_set_virtqueue`: reset, ACKNOWLEDGE, DRIVER,
    /// negotiate `VIRTIO_F_VERSION_1`, verify FEATURES_OK, publish the split-queue addresses,
    /// then DRIVER_OK. `deadline` bounds the reset and status polls.
    pub fn init(&mut self, deadline: u64) -> Result<(), Error> {
        self.healthy = false;
        self.device.write_reg(STATUS, 0)?;
        if !self.poll_reset(deadline)? {
            return Err(Error::DeviceFault);
        }
        self.device.write_reg(STATUS, STATUS_ACKNOWLEDGE)?;
        self.device
            .write_reg(STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER)?;

        self.device
            .write_reg(DEVICE_FEATURES_SEL, FEATURE_PAGE_VERSION)?;
        let page = self.device.read_reg(DEVICE_FEATURES)?;
        if page & FEATURE_VERSION_1 == 0 {
            self.fail();
            return Err(Error::Unsupported);
        }
        self.device.write_reg(DEVICE_FEATURES_SEL, 0)?;
        let _ = self.device.read_reg(DEVICE_FEATURES)?;
        self.device
            .write_reg(DRIVER_FEATURES_SEL, FEATURE_PAGE_VERSION)?;
        self.device.write_reg(DRIVER_FEATURES, FEATURE_VERSION_1)?;
        self.device.write_reg(DRIVER_FEATURES_SEL, 0)?;
        self.device.write_reg(DRIVER_FEATURES, 0)?;

        self.device.write_reg(
            STATUS,
            STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK,
        )?;
        let status = self.device.read_reg(STATUS)?;
        if status & STATUS_FEATURES_OK == 0 {
            self.fail();
            return Err(Error::Unsupported);
        }

        self.device.write_reg(QUEUE_SEL, 0)?;
        let max = self.device.read_reg(QUEUE_NUM_MAX)?;
        if max < u32::from(QUEUE_SIZE) {
            self.fail();
            return Err(Error::Unsupported);
        }
        self.device.write_reg(QUEUE_NUM, u32::from(QUEUE_SIZE))?;
        self.write_address(QUEUE_DESC_LOW, QUEUE_DESC_HIGH, self.addresses.desc)?;
        self.write_address(QUEUE_AVAIL_LOW, QUEUE_AVAIL_HIGH, self.addresses.avail)?;
        self.write_address(QUEUE_USED_LOW, QUEUE_USED_HIGH, self.addresses.used)?;
        self.device.write_reg(QUEUE_READY, 1)?;

        let status = STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK;
        self.device.write_reg(STATUS, status)?;
        let status = self.device.read_reg(STATUS)?;
        if status & STATUS_DRIVER_OK == 0 || status & (STATUS_NEEDS_RESET | STATUS_FAILED) != 0 {
            self.fail();
            return Err(Error::DeviceFault);
        }
        self.healthy = true;
        Ok(())
    }

    /// Submit one writable descriptor and harvest the device's output.
    ///
    /// Mirrors `vtrnd_harvest`: the descriptor points at the device buffer, the avail ring is
    /// published, the queue is notified, and the used ring is polled until the request completes
    /// or `deadline` passes. A device that reports a shorter write, a fault, or no completion
    /// leaves `out` untouched and marks the transport unhealthy.
    pub fn read_seed(&mut self, out: &mut [u8], deadline: u64) -> Result<(), Error> {
        if !self.healthy {
            return Err(Error::Unhealthy);
        }
        if out.len() > DATA_LEN {
            return Err(Error::BufferTooLarge);
        }
        if out.is_empty() {
            return Ok(());
        }

        self.device.write_u64(DESC_TABLE, self.addresses.data)?;
        self.device.write_u32(DESC_TABLE + 8, DATA_LEN as u32)?;
        self.device.write_u16(DESC_TABLE + 12, VRING_DESC_F_WRITE)?;
        self.device.write_u16(DESC_TABLE + 14, 0)?;

        self.device.barrier();
        let slot = AVAIL_RING + 4 + 2 * (self.avail_index as usize % QUEUE_SIZE as usize);
        self.device.write_u16(slot, 0)?;
        self.device.barrier();
        self.device
            .write_u16(AVAIL_RING + 2, self.avail_index.wrapping_add(1))?;
        self.device.barrier();
        self.device.write_reg(QUEUE_NOTIFY, 0)?;

        loop {
            self.device.barrier();
            let used = self.device.read_u16(USED_RING + 2)?;
            if used != self.used_index {
                break;
            }
            if self.device.now() >= deadline {
                self.fail();
                return Err(Error::Timeout);
            }
            core::hint::spin_loop();
        }

        let slot = USED_RING + 4 + 8 * (self.used_index as usize % QUEUE_SIZE as usize);
        let written = self.device.read_u32(slot + 4)? as usize;
        if written < out.len() {
            self.fail();
            return Err(Error::ShortRead);
        }
        if written > DATA_LEN {
            self.fail();
            return Err(Error::DeviceFault);
        }
        self.device.read_bytes(DATA_OFFSET, out)?;
        self.avail_index = self.avail_index.wrapping_add(1);
        self.used_index = self.used_index.wrapping_add(1);
        self.acknowledge();
        Ok(())
    }

    /// True while the transport has not failed.
    #[must_use]
    pub const fn is_healthy(&self) -> bool {
        self.healthy
    }

    fn poll_reset(&mut self, deadline: u64) -> Result<bool, Error> {
        loop {
            if self.device.read_reg(STATUS)? == 0 {
                return Ok(true);
            }
            if self.device.now() >= deadline {
                return Ok(false);
            }
            core::hint::spin_loop();
        }
    }

    fn write_address(&mut self, low: usize, high: usize, address: u64) -> Result<(), Error> {
        self.device.write_reg(low, address as u32)?;
        self.device.write_reg(high, (address >> 32) as u32)
    }

    fn acknowledge(&mut self) {
        if let Ok(status) = self.device.read_reg(INTERRUPT_STATUS) {
            let _ = self.device.write_reg(INTERRUPT_ACK, status);
        }
    }

    fn fail(&mut self) {
        self.healthy = false;
        let _ = self.device.write_reg(STATUS, STATUS_FAILED);
    }
}

#[cfg(test)]
#[path = "virtio_rng_ut.rs"]
mod tests;
