// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Opt-in BCM2711 MMC OR gate. Never clear a controller's status or mask
//! the other controller while waiting for a userland completion.

use super::{Arc, CLAIMED, Errno, Ordering, PRIORITY, SpiState, gic, slot};
use crate::sync::IrqSpinLock;
use raven_pi4::Register;
use raven_pi4::sdio::{CARD_INTERRUPT, Controller, MmcOwners};

const SPI: u32 = 158;
/// Reserved registry sentinel, distinct from an aligned state pointer.
pub(super) const SHARED: u64 = 2;

impl PartialEq for SpiState {
    fn eq(&self, other: &Self) -> bool {
        core::ptr::eq(self, other)
    }
}

#[derive(Clone, Copy)]
struct Registers {
    disk: usize,
    sdio: usize,
}

impl Registers {
    fn map() -> Result<Self, Errno> {
        // Kernel MMIO mappings last for the entire boot. Cache them across
        // worker restarts and never allocate page tables in IRQ context.
        static CACHE: spin::Mutex<Option<Registers>> = spin::Mutex::new(None);
        let mut cache = CACHE.lock();
        if let Some(regs) = *cache {
            return Ok(regs);
        }
        let map = |base| {
            crate::memory::mmio::map_mmio(base, 4096)
                .map(|p| p as usize)
                .map_err(|_| Errno::ENOMEM)
        };
        let regs = Self {
            disk: map(0xfe34_0000)?,
            sdio: map(0xfe30_0000)?,
        };
        *cache = Some(regs);
        Ok(regs)
    }
    fn word(self, source: Controller, offset: usize) -> *mut u32 {
        let base = match source {
            Controller::Emmc2 => self.disk,
            Controller::Sdio => self.sdio,
        };
        base.wrapping_add(offset) as *mut u32
    }
    fn status(self, source: Controller) -> u32 {
        // SAFETY: an aligned combined status word in the permanently mapped SDHCI page.
        unsafe { core::ptr::read_volatile(self.word(source, 0x30)) }
    }
    fn signals(self, source: Controller, value: Option<u32>) -> u32 {
        let word = self.word(source, 0x38);
        // SAFETY: the combined signal-enable word lies within the mapped page.
        // LINE serializes the mask, readback and completion across CPUs.
        unsafe {
            if let Some(mask) = value {
                core::ptr::write_volatile(word, mask);
            }
            core::ptr::read_volatile(word)
        }
    }

    fn card_status_enable(self, enable: bool) {
        let word = self.word(
            Controller::Sdio,
            Register::NormalInterruptStatusEnable.offset(),
        );
        // SAFETY: this is the mapped SDIO status-enable register. LINE
        // serializes the handoff; preserve every bit other than Card Interrupt.
        unsafe {
            let value = core::ptr::read_volatile(word);
            core::ptr::write_volatile(
                word,
                if enable {
                    value | CARD_INTERRUPT
                } else {
                    value & !CARD_INTERRUPT
                },
            );
            let _ = core::ptr::read_volatile(word);
        }
    }
}

struct Line {
    regs: Registers,
    owners: MmcOwners<Arc<SpiState>>,
}
static LINE: IrqSpinLock<Option<Line>> = IrqSpinLock::new(None);

pub(super) fn claim(kind: u32, number: u32, flags: u64) -> Result<Arc<SpiState>, Errno> {
    if number != SPI || flags != 0 {
        return Err(Errno::EINVAL);
    }
    let route = crate::arch::aarch64::fdt::spi_route(SPI);
    if !route.level || route.active_low {
        return Err(Errno::EINVAL);
    }
    let source = if kind == raven_abi::syscall::IRQ_PI4_EMMC2 {
        Controller::Emmc2
    } else {
        Controller::Sdio
    };
    let regs = Registers::map()?;
    let mut state = SpiState::new(SPI, true);
    state.mmc = Some(source);
    let state = Arc::new(state);
    let slot = slot(SPI).ok_or(Errno::EINVAL)?;
    let mut guard = LINE.lock();
    if guard.is_none() {
        if source != Controller::Emmc2 {
            return Err(Errno::ENODEV);
        }
        slot.compare_exchange(0, CLAIMED, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Errno::EBUSY)?;
        if gic::disable(SPI).is_err()
            || gic::set_priority(SPI, PRIORITY).is_err()
            || gic::set_target(SPI, 0).is_err()
            || gic::configure_spi(SPI, true).is_err()
            || gic::clear_pending(SPI).is_err()
        {
            slot.store(0, Ordering::Release);
            return Err(Errno::EINVAL);
        }
        *guard = Some(Line {
            regs,
            owners: MmcOwners::new(),
        });
    }
    let line = guard.as_mut().ok_or(Errno::EIO)?;
    if !line.owners.claim(source, state.clone()) {
        return Err(Errno::EBUSY);
    }
    regs.signals(source, Some(0));
    slot.store(SHARED, Ordering::Release);
    Ok(state)
}

pub(super) fn handle() -> bool {
    let deliveries = {
        let mut guard = LINE.lock();
        let Some(line) = guard.as_mut() else {
            return true;
        };
        let regs = line.regs;
        line.owners.fire(
            |s| regs.status(s),
            |s, v| regs.signals(s, v),
            |enable| regs.card_status_enable(enable),
        )
    };
    for state in deliveries.into_iter().flatten() {
        state.deliver();
    }
    true
}

pub(super) fn arm(source: Controller, state: &Arc<SpiState>, ack: bool) -> Result<(), Errno> {
    let mut guard = LINE.lock();
    let line = guard.as_mut().ok_or(Errno::EIO)?;
    if state.closed.load(Ordering::Acquire) {
        return Err(Errno::EIO);
    }
    if ack && state.pending.load(Ordering::Acquire) == 0 {
        let regs = line.regs;
        line.owners.ack(
            source,
            state,
            |s, v| regs.signals(s, v),
            |enable| regs.card_status_enable(enable),
        );
    }
    // The shared level remains enabled. Clearing GIC pending here could
    // discard a late completion belonging to the other controller.
    gic::enable(SPI).map_err(|_| Errno::EINVAL)
}

pub(super) fn remove(source: Controller, state: &Arc<SpiState>) {
    let mut guard = LINE.lock();
    let Some(line) = guard.as_mut() else {
        return;
    };
    let regs = line.regs;
    if line.owners.remove(source, state, |s, v| regs.signals(s, v)) && line.owners.empty() {
        let _ = gic::disable(SPI);
        let _ = gic::clear_pending(SPI);
        *guard = None;
        if let Some(slot) = slot(SPI) {
            slot.store(0, Ordering::Release);
        }
    }
}
