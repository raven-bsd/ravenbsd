// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Runtime PL011 transmitter. Producers enter under log::SERIAL (sink
//! ordering), then TX (queue and interrupt mask). The ISR takes only TX
//! and drops it before waking a writer. No writer sleeps under either lock.

use super::{BASE, EMERGENCY, ICR_OFFSET, IMSC_OFFSET, MIS_OFFSET, RTIM, RXIM, TXIM};
use crate::sched::{self, wait::WaitQueue};
use crate::sync::IrqSpinLock;
use crate::time::now_ns;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use raven_abi::errno::Errno;
use raven_boot_console::tx::Transmitter;

const CAPACITY: usize = 16384;
const BURST: usize = 16;
const MAX_WRITE: usize = 4096;
const STALL_NS: u64 = 4_000_000_000;
static ACTIVE: AtomicBool = AtomicBool::new(false);
static SPACE: WaitQueue = WaitQueue::new();
static TX: IrqSpinLock<Transmitter<CAPACITY>> = IrqSpinLock::new(Transmitter::new());
static ADMITTED: AtomicU64 = AtomicU64::new(0);
static SENT: AtomicU64 = AtomicU64::new(0);
static HIGH: AtomicU64 = AtomicU64::new(0);
static WAITS: AtomicU64 = AtomicU64::new(0);
static OMITTED: AtomicU64 = AtomicU64::new(0);
static INTERRUPTS: AtomicU64 = AtomicU64::new(0);
static IRQ_NS: AtomicU64 = AtomicU64::new(0);
static MAX_NS: AtomicU64 = AtomicU64::new(0);
static LAST_TICK: AtomicU64 = AtomicU64::new(0);
static MAX_GAP: AtomicU64 = AtomicU64::new(0);

/// Called once the boot transmitter has relinquished the hardware, under SERIAL.
pub fn start() {
    if crate::arch::console::irq_line() != 0 {
        ACTIVE.store(true, Ordering::Release);
    }
}

pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

// All normal IMSC updates are serialized by TX, including RX reconfiguration.
fn mask(bits: u32, enabled: bool) {
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: IMSC is a readable mask register in the mapped PL011 frame.
    unsafe {
        let current = super::read32(base, IMSC_OFFSET);
        let next = if enabled {
            current | bits
        } else {
            current & !bits
        };
        if next != current && !EMERGENCY.load(Ordering::Acquire) {
            super::write32(base, IMSC_OFFSET, next);
        }
    }
}

pub(super) fn set_rx(enabled: bool) {
    let _guard = TX.lock();
    mask(RXIM | RTIM, enabled);
}

fn pump(queue: &mut Transmitter<CAPACITY>) {
    let n = queue.service(BURST, |b| {
        !EMERGENCY.load(Ordering::Acquire) && super::try_write_byte(b)
    });
    SENT.fetch_add(n as u64, Ordering::Relaxed);
    mask(TXIM, queue.pending() != 0);
}

/// Try a whole write. The caller releases SERIAL before waiting for space.
pub fn submit(bytes: &[u8]) -> bool {
    let start = now_ns();
    {
        let mut queue = TX.lock();
        if !queue.enqueue(bytes) {
            return false;
        }
        HIGH.fetch_max(queue.pending() as u64, Ordering::Relaxed);
        ADMITTED.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        // Prime even when idle: the PL011 signals a threshold crossing.
        pump(&mut queue);
    }
    #[cfg(raven_pi4)]
    crate::arch::fb::write_text(bytes);
    MAX_NS.fetch_max(now_ns().saturating_sub(start), Ordering::Relaxed);
    true
}

/// Diagnostics can originate under scheduler locks. The log retains the
/// original record even when the optional console mirror is saturated.
pub fn diagnostic(bytes: &[u8]) {
    if !submit(bytes) {
        OMITTED.fetch_add(bytes.len() as u64, Ordering::Relaxed);
    }
}

/// Sleep until a complete syscall can fit, with a bounded stall deadline.
pub fn wait_for_space(len: usize) -> Result<(), Errno> {
    if len > MAX_WRITE {
        return Err(Errno::EINVAL);
    }
    let id = sched::current_thread().ok_or(Errno::ESRCH)?.id;
    let token = sched::begin_block_interruptible()?;
    sched::add_sleep(
        token,
        now_ns().saturating_add(STALL_NS),
        Errno::ETIMEDOUT.to_ret(),
    );
    let queued = SPACE.enqueue_if(0, 0, || Ok(TX.lock().available() < len));
    let result = match queued {
        Ok(true) => {
            WAITS.fetch_add(1, Ordering::Relaxed);
            let status = sched::block_current();
            SPACE.remove(0, 0, id);
            if status == Errno::ETIMEDOUT.to_ret() {
                Err(Errno::ETIMEDOUT)
            } else if status != 0 {
                Err(Errno::EINTR)
            } else {
                Ok(())
            }
        }
        Ok(false) => Ok(()),
        Err(error) => Err(error),
    };
    sched::end_block(token);
    // Pass the wake to another writer if several complete writes fit or
    // cancellation won the race with a wake. Keep the IRQ bounded.
    if SPACE.len() != 0 && TX.lock().available() >= MAX_WRITE {
        SPACE.wake_one(0, 0);
    }
    result
}

/// Service TX independently of RX/RT on the shared UART interrupt line.
pub fn handle_irq() {
    if !active() || EMERGENCY.load(Ordering::Acquire) {
        return;
    }
    let start = now_ns();
    let wake = {
        let mut queue = TX.lock();
        let base = BASE.load(Ordering::Acquire);
        // SAFETY: MIS reports masked causes; ICR clears only the TX bit.
        unsafe {
            if super::read32(base, MIS_OFFSET) & TXIM == 0 {
                return;
            }
            super::write32(base, ICR_OFFSET, TXIM);
        }
        pump(&mut queue);
        queue.available() >= MAX_WRITE
    };
    if wake {
        SPACE.wake_one(0, 0);
    }
    let elapsed = now_ns().saturating_sub(start);
    INTERRUPTS.fetch_add(1, Ordering::Relaxed);
    IRQ_NS.fetch_add(elapsed, Ordering::Relaxed);
    MAX_NS.fetch_max(elapsed, Ordering::Relaxed);
}

/// Sample the timer on CPU 0, the UART interrupt target.
pub fn tick() {
    if active() {
        let now = now_ns();
        let last = LAST_TICK.swap(now, Ordering::Relaxed);
        if last != 0 {
            MAX_GAP.fetch_max(now.saturating_sub(last), Ordering::Relaxed);
        }
    }
}

/// Return a snapshot outside the producer and interrupt paths.
pub fn counters() -> [u64; 8] {
    [
        &ADMITTED,
        &SENT,
        &HIGH,
        &WAITS,
        &OMITTED,
        &INTERRUPTS,
        &IRQ_NS,
        &MAX_NS,
    ]
    .map(|counter| counter.load(Ordering::Relaxed))
}

pub fn timer_gap() -> u64 {
    MAX_GAP.load(Ordering::Relaxed)
}

/// Terminal shutdown may run with interrupts disabled. Drain in bounded
/// batches without holding the queue lock across the wire wait.
pub fn finish() {
    if !active() || EMERGENCY.load(Ordering::Acquire) {
        return;
    }
    let start = now_ns();
    loop {
        {
            let mut queue = TX.lock();
            pump(&mut queue);
            if queue.pending() == 0 {
                break;
            }
        }
        if now_ns().saturating_sub(start) >= STALL_NS {
            return;
        }
        core::hint::spin_loop();
    }
    let _ = super::drain_tx();
}

/// Exercise the production interrupt path on virt, including a full-queue
/// panic with TX held. Finish the normal test only after IRQ-driven drain.
#[cfg(not(raven_pi4))]
pub fn selftest(fatal: bool) -> ! {
    crate::log::finish_boot().expect("handoff");
    assert!(active());
    if fatal {
        let mut queue = TX.lock();
        assert!(queue.enqueue(&[b'x'; MAX_WRITE]));
        while queue.available() >= MAX_WRITE {
            assert!(queue.enqueue(&[b'x'; MAX_WRITE]));
        }
        panic!("uart-tx emergency takeover");
    }
    let line = b"uart-tx: 0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ\n";
    for _ in 0..300 {
        crate::log::write_bytes(line).expect("console admission");
    }
    let start = now_ns();
    while TX.lock().pending() != 0 {
        assert!(now_ns().saturating_sub(start) < STALL_NS, "TX stalled");
        sched::sleep::sleep_ns(1_000_000);
    }
    let [input, wire, _, _, omitted, irqs, _, _] = counters();
    assert_eq!(input, 300u64.saturating_mul(line.len() as u64));
    assert_eq!(wire, input.saturating_add(300));
    assert_eq!(omitted, 0);
    assert!(irqs > 0);
    sched::sleep::sleep_ns(10_000_000);
    assert_eq!(counters()[5], irqs);
    crate::log::marker_line(format_args!(
        "uart-tx: ok bytes={input} wire={wire} irqs={irqs}"
    ));
    crate::boot::exit_qemu(0x10)
}
