// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! IRQ dispatch from the exception vectors.
//!
//! The vector entry saves a full trap frame and calls [`dispatch`] with interrupts masked for the
//! duration (the CPU masks IRQ on exception entry). The handler acknowledges the GIC, routes the
//! interrupt to the timer or a driver `Irq` object, signals end-of-interrupt and then gives the
//! scheduler a chance to switch before the frame is restored. The scheduler accounting itself
//! allocates nothing; the final return-to-user handoff may build one signal frame for a crossed
//! `RLIMIT_CPU`, exactly as the syscall return path does.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::arch::aarch64::vectors::{TrapFrame, deliver_signal};
use crate::arch::aarch64::{gic, timer};
use crate::process::status;
use crate::sched;

static IRQ_COUNT: AtomicU64 = AtomicU64::new(0);
/// PPI number of the timer, zero until [`set_timer`].
static TIMER_IRQ: AtomicU32 = AtomicU32::new(0);
/// SPI number of the PL011 receive line, zero until the console routes it.
static UART_IRQ: AtomicU32 = AtomicU32::new(0);
/// Spurious GIC acknowledgements (no interrupt to service).
static SPURIOUS: AtomicU64 = AtomicU64::new(0);
/// Interrupts with no owner; counted instead of logged in interrupt context.
static UNEXPECTED: AtomicU64 = AtomicU64::new(0);

/// Record the timer interrupt line (called after GIC/timer init).
pub fn set_timer(irq: u32) {
    TIMER_IRQ.store(irq, Ordering::Release);
}

/// The timer interrupt line recorded by [`set_timer`].
#[must_use]
pub fn timer_irq() -> u32 {
    TIMER_IRQ.load(Ordering::Acquire)
}

/// Record the PL011 receive interrupt line.
pub fn set_uart_irq(irq: u32) {
    UART_IRQ.store(irq, Ordering::Release);
}

/// The PL011 receive interrupt line, or zero.
#[must_use]
pub fn uart_irq() -> u32 {
    UART_IRQ.load(Ordering::Acquire)
}

/// Number of interrupts dispatched since boot.
pub fn count() -> u64 {
    IRQ_COUNT.load(Ordering::Acquire)
}

/// Report and clear the interrupt-context counters. Process context only.
pub fn flush_spurious() {
    let spurious = SPURIOUS.swap(0, Ordering::AcqRel);
    if spurious != 0 {
        crate::kprintln!("irq: spurious interrupts={spurious}");
    }
    let unexpected = UNEXPECTED.swap(0, Ordering::AcqRel);
    if unexpected != 0 {
        crate::kprintln!("irq: unexpected interrupts={unexpected}");
    }
}

fn note_unexpected() {
    UNEXPECTED.fetch_add(1, Ordering::Relaxed);
}

/// Handle one IRQ exception. Called from `exception_dispatch` for the IRQ vector slots.
///
/// `from_user` is true for the lower-EL slots: only those may be preempted on return (the x86-64
/// `timer_return(from_user)` policy). Returns after the interrupt and any resulting context
/// switch; the vector then restores the interrupted frame.
pub fn dispatch(from_user: bool, frame: &mut TrapFrame) {
    let raw = gic::acknowledge();
    let id = gic::interrupt_id(raw);
    if gic::is_spurious(id) {
        SPURIOUS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    IRQ_COUNT.fetch_add(1, Ordering::Relaxed);

    if id < 16 {
        match id {
            0 => {
                // Reschedule IPI: the sender already set this CPU's `need_resched`; the idle
                // loop or the return-to-user path performs the switch.
                gic::eoi(raw);
                if sched::initialized() {
                    sched::irq_return(from_user);
                }
                return;
            }
            1 => sched::smp::shootdown::handle_ipi(),
            #[cfg(feature = "boot-modules")]
            2 => crate::module::rendezvous::handle_ipi(),
            _ => {}
        }
        gic::eoi(raw);
        return;
    }

    let timer_irq = id == TIMER_IRQ.load(Ordering::Acquire);
    if timer_irq {
        if sched::smp::percpu::this_cpu() == 0 {
            timer::handle();
            super::serial::tx::tick();
        } else {
            timer::rearm();
            crate::time::on_ap_tick();
        }
    } else if id != 0 && id == uart_irq() {
        crate::arch::aarch64::console::handle_irq();
    } else if gic::is_spi(id) {
        if !crate::driver::irq::handle_spi(id) {
            // An unclaimed line must not storm; masking it also makes the next `IRQ_CREATE`
            // start from a quiet source.
            note_unexpected();
            let _ = gic::disable(id);
        }
    } else {
        note_unexpected();
        let _ = gic::disable(id);
    }

    gic::eoi(raw);
    if sched::initialized() {
        sched::tick(timer_irq.then_some(from_user));
        if from_user {
            deliver_cpu_limit(frame);
        }
        sched::irq_return(from_user);
    }
}

/// Apply a crossed `RLIMIT_CPU` at the timer's user-return boundary.
///
/// FreeBSD `lim_cb` queues `SIGXCPU`/`SIGKILL` and `ast()` delivers on the way back to user mode.
/// The tick has already released its scheduler locks; this is the same split for an EL0 process
/// that never makes a syscall.
fn deliver_cpu_limit(frame: &mut TrapFrame) {
    match sched::cpu_limit_due(crate::time::now_ns()) {
        #[cfg(feature = "boot-modules")]
        status::CpuLimitAction::None if crate::module::signals::pending_current() => {
            deliver_signal(frame);
        }
        status::CpuLimitAction::None => {}
        status::CpuLimitAction::Signal => {
            let Some(process) = crate::process::current() else {
                return;
            };
            let _ = crate::process::deliver_signal(&process, status::SIGXCPU, 0);
            deliver_signal(frame);
        }
        status::CpuLimitAction::Kill => {
            crate::process::exit_process((status::SIGKILL as i32).wrapping_neg());
        }
    }
}
