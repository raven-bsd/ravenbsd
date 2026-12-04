// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! QEMU `virt` virtio-rng boot seed.
//!
//! The aarch64 release cell runs on QEMU's `virt` machine with the modern virtio-mmio
//! transport. The machine describes 32 slots at `0x0a00_0000` (`virtio_mmio@a000000` through
//! `virtio_mmio@a003e00`, 0x200 bytes each); the populated slot depends on the device order, so
//! every slot's identity page is probed and the one whose `DeviceID` is 4 (entropy) is used.
//! The transport itself lives in `raven_entropy::virtio_rng` and is host-tested there; this
//! module maps the register window, allocates the split-queue pages and supplies the tick clock.
//!
//! Sources: FreeBSD `sys/dev/virtio/random/virtio_random.c` and
//! `sys/dev/virtio/mmio/virtio_mmio.c` @ `133344405f532bd54ff3629a77d4c4e062f01fdb`
//! (BSD-2-Clause). The kernel never claims entropy for a real board: the Pi 4 keeps its RNG200
//! path and this module is compiled only for the non-Pi4 aarch64 image.

use super::arch_timer;
use super::raven_entropy::virtio_rng::{
    Device, Error, Identity, QueueAddresses, REGION_SIZE, VirtioRng,
};
use crate::kprintln;
use crate::memory::{frame, mmio};
use crate::sync::IrqSpinLock;

/// QEMU `virt` virtio-mmio window base, matching the machine's device tree.
const VIRTIO_MMIO_BASE: u64 = 0x0a00_0000;
/// The 32 transport slots of QEMU `virt`, 0x200 bytes each.
const VIRTIO_MMIO_SIZE: usize = 0x4000;
/// One transport slot.
const SLOT_STRIDE: usize = 0x200;
/// Number of transport slots in the window.
const SLOT_COUNT: usize = VIRTIO_MMIO_SIZE / SLOT_STRIDE;
/// The register page of one slot.
const REGISTER_WINDOW: usize = 0x200;
/// Two pages hold the split queue and the device output buffer.
const QUEUE_PAGES: u64 = 2;
/// Bounded 10 ms poll for the device seed, the same budget as the Pi 4 RNG200 seed.
const SEED_TIMEOUT_DIVISOR: u64 = 100;

const _: () = assert!(REGION_SIZE as u64 == QUEUE_PAGES * frame::PAGE_SIZE);

/// The probed transport, kept for a later reseed. It stays mapped for the life of the kernel.
static QEMU_RNG: IrqSpinLock<Option<VirtioRng<HwDevice>>> = IrqSpinLock::new(None);

/// Take one qualified 40-byte seed from the QEMU virtio-rng device.
///
/// The first call probes the slots and completes the transport handshake; later calls submit a
/// fresh request on the same queue. A missing device, a handshake failure, a timeout or a short
/// write returns `None` and drops the transport, so the pool stays fail-closed.
pub fn seed() -> Option<[u8; super::raven_entropy::SEED_SIZE]> {
    let mut guard = QEMU_RNG.lock();
    if guard.is_none() {
        *guard = probe();
    }
    let rng = guard.as_mut()?;
    let deadline = deadline();
    let mut seed = [0u8; super::raven_entropy::SEED_SIZE];
    match rng.read_seed(&mut seed, deadline) {
        Ok(()) => Some(seed),
        Err(error) => {
            kprintln!("entropy: virtio {error:?}");
            *guard = None;
            None
        }
    }
}

/// Probe every QEMU `virt` slot for the modern virtio entropy device and initialise it.
fn probe() -> Option<VirtioRng<HwDevice>> {
    let base = mmio::map_mmio(VIRTIO_MMIO_BASE, VIRTIO_MMIO_SIZE).ok()? as usize;
    for slot in 0..SLOT_COUNT {
        let registers = base.checked_add(slot.checked_mul(SLOT_STRIDE)?)?;
        let identity = Identity {
            magic: read_register(registers, 0x000)?,
            version: read_register(registers, 0x004)?,
            device_id: read_register(registers, 0x008)?,
        };
        if !identity.is_entropy() {
            continue;
        }
        return initialise(registers);
    }
    None
}

/// Map the queue pages and complete the transport handshake for one slot.
fn initialise(registers: usize) -> Option<VirtioRng<HwDevice>> {
    let physical = frame::alloc_contiguous(QUEUE_PAGES, 1, u64::MAX / frame::PAGE_SIZE)?;
    let queue = frame::phys_to_virt(physical) as usize;
    if queue == 0 {
        let _ = frame::free_frame(physical);
        return None;
    }
    // SAFETY: `alloc_contiguous` returned QUEUE_PAGES contiguous frames and `phys_to_virt`
    // returned their HHDM mapping; REGION_SIZE is exactly those two pages.
    unsafe {
        core::ptr::write_bytes(queue as *mut u8, 0, REGION_SIZE);
    }
    let mut rng = VirtioRng::new(
        HwDevice { registers, queue },
        QueueAddresses::from_base(physical.0),
    );
    if let Err(error) = rng.init(deadline()) {
        kprintln!("entropy: virtio init failed {error:?}");
        let _ = frame::free_frame(physical);
        return None;
    }
    Some(rng)
}

/// The bounded device deadline in architecture counter ticks.
fn deadline() -> u64 {
    let timeout = (arch_timer::frequency() / SEED_TIMEOUT_DIVISOR).max(1);
    arch_timer::read_counter().saturating_add(timeout)
}

/// Read one transport register during the slot scan.
fn read_register(registers: usize, offset: usize) -> Option<u32> {
    let address = registers.checked_add(offset)?;
    // SAFETY: the slot scan reads only the first three words of a mapped 0x200-byte transport
    // window; `registers` points inside the window mapped by `probe`.
    Some(unsafe { core::ptr::read_volatile(address as *const u32) })
}

/// The kernel-side register and queue-memory backend for `raven_entropy::virtio_rng`.
struct HwDevice {
    registers: usize,
    queue: usize,
}

impl HwDevice {
    fn register_address(&self, offset: usize) -> Result<usize, Error> {
        let end = offset.checked_add(4).ok_or(Error::Io)?;
        if end > REGISTER_WINDOW {
            return Err(Error::Io);
        }
        self.registers.checked_add(offset).ok_or(Error::Io)
    }

    fn queue_address(&self, offset: usize, len: usize) -> Result<usize, Error> {
        let end = offset.checked_add(len).ok_or(Error::Io)?;
        if end > REGION_SIZE {
            return Err(Error::Io);
        }
        self.queue.checked_add(offset).ok_or(Error::Io)
    }
}

impl Device for HwDevice {
    fn read_reg(&mut self, offset: usize) -> Result<u32, Error> {
        let address = self.register_address(offset)?;
        // SAFETY: `address` is four-byte aligned (all register offsets are multiples of four)
        // and inside the device-nGnRE transport window mapped by `probe`.
        Ok(unsafe { core::ptr::read_volatile(address as *const u32) })
    }

    fn write_reg(&mut self, offset: usize, value: u32) -> Result<(), Error> {
        let address = self.register_address(offset)?;
        // SAFETY: `address` is four-byte aligned and inside the mapped transport window.
        unsafe {
            core::ptr::write_volatile(address as *mut u32, value);
        }
        Ok(())
    }

    fn read_u16(&mut self, offset: usize) -> Result<u16, Error> {
        let address = self.queue_address(offset, 2)?;
        // SAFETY: `address` is two-byte aligned (every ring offset is even) and inside the
        // queue region; the device and the CPU order these accesses with `barrier`.
        Ok(unsafe { core::ptr::read_volatile(address as *const u16) })
    }

    fn write_u16(&mut self, offset: usize, value: u16) -> Result<(), Error> {
        let address = self.queue_address(offset, 2)?;
        // SAFETY: `address` is two-byte aligned and inside the queue region.
        unsafe {
            core::ptr::write_volatile(address as *mut u16, value);
        }
        Ok(())
    }

    fn read_u32(&mut self, offset: usize) -> Result<u32, Error> {
        let address = self.queue_address(offset, 4)?;
        // SAFETY: `address` is four-byte aligned and inside the queue region.
        Ok(unsafe { core::ptr::read_volatile(address as *const u32) })
    }

    fn write_u32(&mut self, offset: usize, value: u32) -> Result<(), Error> {
        let address = self.queue_address(offset, 4)?;
        // SAFETY: `address` is four-byte aligned and inside the queue region.
        unsafe {
            core::ptr::write_volatile(address as *mut u32, value);
        }
        Ok(())
    }

    fn write_u64(&mut self, offset: usize, value: u64) -> Result<(), Error> {
        let address = self.queue_address(offset, 8)?;
        // SAFETY: the descriptor address field is eight-byte aligned and inside the queue
        // region.
        unsafe {
            core::ptr::write_volatile(address as *mut u64, value);
        }
        Ok(())
    }

    fn read_bytes(&mut self, offset: usize, out: &mut [u8]) -> Result<(), Error> {
        let address = self.queue_address(offset, out.len())?;
        // SAFETY: the source range was checked inside the queue region and `out` is a valid
        // writable slice of the same length; the ranges do not overlap because `out` is stack
        // memory owned by the caller.
        unsafe {
            core::ptr::copy_nonoverlapping(address as *const u8, out.as_mut_ptr(), out.len());
        }
        Ok(())
    }

    fn barrier(&mut self) {
        // SAFETY: a full system barrier has no operands or memory side effects of its own.
        unsafe {
            core::arch::asm!("dsb sy", options(nostack, preserves_flags));
        }
    }

    fn now(&mut self) -> u64 {
        arch_timer::read_counter()
    }
}
