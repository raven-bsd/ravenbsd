// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Timer-sampled CPU accounting, following FreeBSD `kern_clock.c` (`cp_time`, `cp_times`).

use core::sync::atomic::{AtomicU64, Ordering};
use raven_abi::observe::CpuStats;
use raven_sched_core::load::LoadAverage;

use crate::sync::IrqSpinLock;

#[cfg(target_arch = "aarch64")]
use crate::arch::aarch64::timer::HZ;
#[cfg(target_arch = "x86_64")]
use crate::arch::x86_64::timer::HZ;

const TICK_NS: u64 = 1_000_000_000 / HZ as u64;
const LOAD_PERIOD_NS: u64 = 5_000_000_000;
const RUNNABLE_PERIOD_NS: u64 = 50_000_000;

struct Cpu {
    user: AtomicU64,
    system: AtomicU64,
    idle: AtomicU64,
    runnable: AtomicU64,
    next_runnable: AtomicU64,
}

static CPUS: [Cpu; super::MAX_CPUS] = [const {
    Cpu {
        user: AtomicU64::new(0),
        system: AtomicU64::new(0),
        idle: AtomicU64::new(0),
        runnable: AtomicU64::new(0),
        next_runnable: AtomicU64::new(0),
    }
}; super::MAX_CPUS];
static NEXT_LOAD: AtomicU64 = AtomicU64::new(LOAD_PERIOD_NS);
static LOAD: IrqSpinLock<LoadAverage> = IrqSpinLock::new(LoadAverage::new());

pub(super) fn tick(cpu: usize, now: u64, user: bool, idle: bool, queued: impl FnOnce() -> usize) {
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

    if now >= counters.next_runnable.load(Ordering::Relaxed) {
        counters
            .next_runnable
            .store(now.saturating_add(RUNNABLE_PERIOD_NS), Ordering::Relaxed);
        counters.runnable.store(
            queued().saturating_add(usize::from(!idle)) as u64,
            Ordering::Relaxed,
        );
    }
    if cpu == 0 && now >= NEXT_LOAD.load(Ordering::Relaxed) {
        NEXT_LOAD.store(now.saturating_add(LOAD_PERIOD_NS), Ordering::Relaxed);
        LOAD.lock().sample(runnable() as usize);
    }
}

pub(crate) fn runnable() -> u64 {
    CPUS.iter()
        .map(|cpu| cpu.runnable.load(Ordering::Relaxed))
        .sum()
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
