// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Timer-sampled CPU accounting, following FreeBSD `kern_clock.c` (`cp_time`, `cp_times`).

use core::sync::atomic::{AtomicU64, Ordering};
use raven_abi::observe::CpuStats;
use raven_sched_core::load::{LoadAverage, RunnableWindow};

use crate::sync::IrqSpinLock;

#[cfg(target_arch = "aarch64")]
use crate::arch::aarch64::timer::HZ;
#[cfg(target_arch = "x86_64")]
use crate::arch::x86_64::timer::HZ;

const TICK_NS: u64 = 1_000_000_000 / HZ as u64;
const LOAD_PERIOD_NS: u64 = 5_000_000_000;

struct Cpu {
    user: AtomicU64,
    system: AtomicU64,
    idle: AtomicU64,
    runnable: AtomicU64,
    window: IrqSpinLock<RunnableWindow>,
}

static CPUS: [Cpu; super::MAX_CPUS] = [const {
    Cpu {
        user: AtomicU64::new(0),
        system: AtomicU64::new(0),
        idle: AtomicU64::new(0),
        runnable: AtomicU64::new(0),
        window: IrqSpinLock::new(RunnableWindow::new()),
    }
}; super::MAX_CPUS];
static NEXT_LOAD: AtomicU64 = AtomicU64::new(LOAD_PERIOD_NS);
static LOAD: IrqSpinLock<LoadAverage> = IrqSpinLock::new(LoadAverage::new());
static RUNNABLE: AtomicU64 = AtomicU64::new(0);

/// Called under the owning CPU slot lock. Normal running-to-running
/// switches leave the population unchanged and need no clock read.
pub(super) fn transition(cpu: usize, count: usize) {
    if cpu >= super::smp::online_cpus() {
        return;
    }
    let Some(counters) = CPUS.get(cpu) else {
        return;
    };
    let old = counters.runnable.load(Ordering::Relaxed);
    let new = count as u64;
    if old == new {
        return;
    }
    counters.window.lock().change(crate::time::now_ns(), count);
    counters.runnable.store(new, Ordering::Relaxed);
    // A single total keeps a reader from summing both sides of a steal.
    if new > old {
        RUNNABLE.fetch_add(new.saturating_sub(old), Ordering::Relaxed);
    } else {
        RUNNABLE.fetch_sub(old.saturating_sub(new), Ordering::Relaxed);
    }
}

pub(super) fn tick(cpu: usize, now: u64, user: bool, idle: bool) {
    let Some(counters) = CPUS.get(cpu) else {
        return;
    };
    let kind = if idle {
        &counters.idle
    } else if user {
        &counters.user
    } else {
        &counters.system
    };
    kind.fetch_add(TICK_NS, Ordering::Relaxed);

    if cpu == 0 && now >= NEXT_LOAD.load(Ordering::Relaxed) {
        NEXT_LOAD.store(now.saturating_add(LOAD_PERIOD_NS), Ordering::Relaxed);
        // Never acquire a second scheduler slot here. Take each independent
        // accumulator in turn, reading the clock under its lock.
        let mut mean = 0u64;
        for core in CPUS.iter().take(super::smp::online_cpus()) {
            mean = mean.saturating_add(core.window.lock().fold(crate::time::now_ns()));
        }
        LOAD.lock().sample_fixed(mean);
    }
}

pub(crate) fn runnable() -> u64 {
    RUNNABLE.load(Ordering::Relaxed)
}

pub(crate) fn load() -> [u64; 3] {
    LOAD.lock().hundredths()
}

pub(crate) fn read(index: usize) -> Option<CpuStats> {
    let cpu = CPUS.get(index)?;
    let user_ns = cpu.user.load(Ordering::Relaxed);
    let system_ns = cpu.system.load(Ordering::Relaxed);
    let idle_ns = cpu.idle.load(Ordering::Relaxed);
    (user_ns != 0 || system_ns != 0 || idle_ns != 0).then_some(CpuStats {
        index: index as u64,
        user_ns,
        system_ns,
        idle_ns,
    })
}
