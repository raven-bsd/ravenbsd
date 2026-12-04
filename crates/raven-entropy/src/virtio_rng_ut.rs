// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the virtio-rng transport state machine.
//!
//! The fake implements the register file and the split-ring queue memory of a modern
//! virtio-mmio entropy device, so the tests exercise the same sequence the kernel drives.

use super::*;

/// The fake device's register file is one 0x200-byte transport window.
const REG_WORDS: usize = 0x200 / 4;

struct FakeDevice {
    regs: [u32; REG_WORDS],
    queue: [u8; REGION_SIZE],
    tick: u64,
    complete: bool,
    short: Option<usize>,
    no_version_1: bool,
    drop_features_ok: bool,
    status_history: [u32; 8],
    status_count: usize,
}

impl FakeDevice {
    fn new() -> Self {
        let mut regs = [0u32; REG_WORDS];
        regs[MAGIC_VALUE / 4] = MAGIC;
        regs[VERSION_REG / 4] = VERSION;
        regs[DEVICE_ID_REG / 4] = DEVICE_ID;
        regs[QUEUE_NUM_MAX / 4] = 16;
        Self {
            regs,
            queue: [0u8; REGION_SIZE],
            tick: 0,
            complete: true,
            short: None,
            no_version_1: false,
            drop_features_ok: false,
            status_history: [0u32; 8],
            status_count: 0,
        }
    }

    fn device_features(&self) -> u32 {
        if self.regs[DEVICE_FEATURES_SEL / 4] == FEATURE_PAGE_VERSION && !self.no_version_1 {
            FEATURE_VERSION_1
        } else {
            0
        }
    }

    fn complete_request(&mut self) {
        let used = u16::from_le_bytes([self.queue[USED_RING + 2], self.queue[USED_RING + 3]]);
        let slot = USED_RING + 4 + 8 * (used as usize % QUEUE_SIZE as usize);
        let requested = u32::from_le_bytes([
            self.queue[DESC_TABLE + 8],
            self.queue[DESC_TABLE + 9],
            self.queue[DESC_TABLE + 10],
            self.queue[DESC_TABLE + 11],
        ]);
        let written = self
            .short
            .map_or(requested, |short| u32::try_from(short).unwrap_or(0));
        for index in 0..DATA_LEN {
            self.queue[DATA_OFFSET + index] = (index as u8).wrapping_mul(7).wrapping_add(3);
        }
        self.queue[slot..slot + 4].copy_from_slice(&0u32.to_le_bytes());
        self.queue[slot + 4..slot + 8].copy_from_slice(&written.to_le_bytes());
        self.queue[USED_RING + 2..USED_RING + 4]
            .copy_from_slice(&used.wrapping_add(1).to_le_bytes());
        self.regs[INTERRUPT_STATUS / 4] = 1;
    }

    fn statuses(&self) -> &[u32] {
        &self.status_history[..self.status_count.min(self.status_history.len())]
    }
}

impl Device for FakeDevice {
    fn read_reg(&mut self, offset: usize) -> Result<u32, Error> {
        let index = offset / 4;
        if !offset.is_multiple_of(4) || index >= REG_WORDS {
            return Err(Error::Io);
        }
        if offset == DEVICE_FEATURES {
            return Ok(self.device_features());
        }
        Ok(self.regs[index])
    }

    fn write_reg(&mut self, offset: usize, value: u32) -> Result<(), Error> {
        let index = offset / 4;
        if !offset.is_multiple_of(4) || index >= REG_WORDS {
            return Err(Error::Io);
        }
        match offset {
            STATUS => {
                let mut stored = value & 0xff;
                if stored & STATUS_FEATURES_OK != 0 && self.drop_features_ok {
                    stored &= !STATUS_FEATURES_OK;
                }
                self.regs[index] = stored;
                if self.status_count < self.status_history.len() {
                    self.status_history[self.status_count] = stored;
                    self.status_count += 1;
                }
            }
            QUEUE_NOTIFY if self.complete => self.complete_request(),
            INTERRUPT_ACK => self.regs[INTERRUPT_STATUS / 4] = 0,
            _ => self.regs[index] = value,
        }
        Ok(())
    }

    fn read_u16(&mut self, offset: usize) -> Result<u16, Error> {
        let bytes = self.queue.get(offset..offset + 2).ok_or(Error::Io)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn write_u16(&mut self, offset: usize, value: u16) -> Result<(), Error> {
        let bytes = self.queue.get_mut(offset..offset + 2).ok_or(Error::Io)?;
        bytes.copy_from_slice(&value.to_le_bytes());
        Ok(())
    }

    fn read_u32(&mut self, offset: usize) -> Result<u32, Error> {
        let bytes = self.queue.get(offset..offset + 4).ok_or(Error::Io)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn write_u32(&mut self, offset: usize, value: u32) -> Result<(), Error> {
        let bytes = self.queue.get_mut(offset..offset + 4).ok_or(Error::Io)?;
        bytes.copy_from_slice(&value.to_le_bytes());
        Ok(())
    }

    fn write_u64(&mut self, offset: usize, value: u64) -> Result<(), Error> {
        let bytes = self.queue.get_mut(offset..offset + 8).ok_or(Error::Io)?;
        bytes.copy_from_slice(&value.to_le_bytes());
        Ok(())
    }

    fn read_bytes(&mut self, offset: usize, out: &mut [u8]) -> Result<(), Error> {
        let bytes = self
            .queue
            .get(offset..offset + out.len())
            .ok_or(Error::Io)?;
        out.copy_from_slice(bytes);
        Ok(())
    }

    fn barrier(&mut self) {}

    fn now(&mut self) -> u64 {
        self.tick = self.tick.saturating_add(1);
        self.tick
    }
}

fn addresses() -> QueueAddresses {
    QueueAddresses::from_base(0x4000_0000)
}

fn initialised() -> VirtioRng<FakeDevice> {
    let mut rng = VirtioRng::new(FakeDevice::new(), addresses());
    rng.init(1_000).expect("init");
    rng
}

#[test]
fn identity_accepts_only_the_modern_entropy_slot() {
    assert!(
        Identity {
            magic: MAGIC,
            version: VERSION,
            device_id: DEVICE_ID,
        }
        .is_entropy()
    );
    assert!(
        !Identity {
            magic: MAGIC,
            version: 1,
            device_id: DEVICE_ID,
        }
        .is_entropy()
    );
    assert!(
        !Identity {
            magic: MAGIC,
            version: VERSION,
            device_id: 0,
        }
        .is_entropy()
    );
    assert!(
        !Identity {
            magic: 0,
            version: VERSION,
            device_id: DEVICE_ID,
        }
        .is_entropy()
    );
}

#[test]
fn layout_keeps_every_ring_inside_the_queue_page() {
    assert_eq!(AVAIL_RING, 128);
    assert_eq!(USED_RING, 152);
    let addresses = addresses();
    assert_eq!(addresses.desc, 0x4000_0000);
    assert_eq!(addresses.avail, 0x4000_0080);
    assert_eq!(addresses.used, 0x4000_0098);
    assert_eq!(addresses.data, 0x4000_1000);
}

#[test]
fn init_follows_the_freebsd_reset_feature_and_queue_sequence() {
    let rng = initialised();
    let device = &rng.device;
    assert_eq!(device.statuses(), &[0u32, 1, 3, 11, 15]);
    assert_eq!(device.regs[QUEUE_NUM / 4], u32::from(QUEUE_SIZE));
    assert_eq!(device.regs[QUEUE_READY / 4], 1);
    assert_eq!(device.regs[QUEUE_DESC_LOW / 4], 0x4000_0000);
    assert_eq!(device.regs[QUEUE_DESC_HIGH / 4], 0);
    assert_eq!(device.regs[QUEUE_AVAIL_LOW / 4], 0x4000_0080);
    assert_eq!(device.regs[QUEUE_USED_LOW / 4], 0x4000_0098);
    assert!(rng.is_healthy());
}

#[test]
fn complete_requests_advance_both_rings_and_return_device_bytes() {
    let mut rng = initialised();
    let mut first = [0u8; 40];
    rng.read_seed(&mut first, 1_000).expect("first");
    let expected: [u8; 40] =
        core::array::from_fn(|index| (index as u8).wrapping_mul(7).wrapping_add(3));
    assert_eq!(first, expected);

    let mut second = [0u8; 40];
    rng.read_seed(&mut second, 1_000).expect("second");
    assert_eq!(second, expected);
    let device = &rng.device;
    assert_eq!(
        u16::from_le_bytes([device.queue[AVAIL_RING + 2], device.queue[AVAIL_RING + 3]]),
        2
    );
    assert_eq!(
        u16::from_le_bytes([device.queue[USED_RING + 2], device.queue[USED_RING + 3]]),
        2
    );
}

#[test]
fn a_short_device_write_is_refused_without_touching_the_output() {
    let mut rng = VirtioRng::new(FakeDevice::new(), addresses());
    rng.device.short = Some(8);
    rng.init(1_000).expect("init");
    let mut out = [0xa5u8; 40];
    assert_eq!(rng.read_seed(&mut out, 1_000), Err(Error::ShortRead));
    assert_eq!(out, [0xa5u8; 40]);
    assert!(!rng.is_healthy());
}

#[test]
fn a_silent_device_times_out_without_touching_the_output() {
    let mut rng = VirtioRng::new(FakeDevice::new(), addresses());
    rng.device.complete = false;
    rng.init(1_000).expect("init");
    let mut out = [0xa5u8; 40];
    assert_eq!(rng.read_seed(&mut out, 10), Err(Error::Timeout));
    assert_eq!(out, [0xa5u8; 40]);
    assert!(!rng.is_healthy());
    assert_eq!(rng.read_seed(&mut out, 10), Err(Error::Unhealthy));
}

#[test]
fn a_device_without_version_one_is_rejected() {
    let mut rng = VirtioRng::new(FakeDevice::new(), addresses());
    rng.device.no_version_1 = true;
    assert_eq!(rng.init(1_000), Err(Error::Unsupported));
    assert!(!rng.is_healthy());
}

#[test]
fn a_rejected_features_ok_bit_is_refused() {
    let mut rng = VirtioRng::new(FakeDevice::new(), addresses());
    rng.device.drop_features_ok = true;
    assert_eq!(rng.init(1_000), Err(Error::Unsupported));
    assert!(!rng.is_healthy());
}

#[test]
fn an_oversized_request_is_refused_before_touching_the_device() {
    let mut rng = initialised();
    let mut out = [0u8; DATA_LEN + 1];
    assert_eq!(rng.read_seed(&mut out, 1_000), Err(Error::BufferTooLarge));
    assert!(rng.is_healthy());
}

#[test]
fn a_zero_length_request_is_a_no_op() {
    let mut rng = initialised();
    assert_eq!(rng.read_seed(&mut [], 1_000), Ok(()));
    assert!(rng.is_healthy());
}
