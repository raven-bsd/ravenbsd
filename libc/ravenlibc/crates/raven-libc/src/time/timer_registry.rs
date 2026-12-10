// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The synchronized POSIX-timer registry: identity, clock, lifetime and arm state.
//!
//! FreeBSD `sys/kern/kern_time.c` keeps the per-process timers in `p_itimers->its_timers` under
//! `PROC_LOCK`, and `itimer_find` refuses an entry whose `ITF_DELETING` flag is set; the timer
//! object is kept alive by `it_usecount` while a clock operation runs without `PROC_LOCK`
//! (`kern_ktimer_create` line 1276, `itimer_find` line 1395, `kern_ktimer_delete` line 1414,
//! `kern_ktimer_settime` line 1470, `kern_ktimer_gettime` line 1512). This module ports the
//! identity/lookup/lifetime behaviour to the libc registry with one exclusion over the table and
//! the handle vector. RavenBSD divergence: the libc has no sleep primitive for FreeBSD's
//! usecount wait loop, so the registry lock is held across the short kernel timer call instead of
//! dropping it; a delete therefore cannot close a handle an arm, get or overrun call is using.

use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, Ordering};

use alloc::vec::Vec;

use raven_abi::types::Handle;
use raven_libc_abi::errno::EINVAL;
use raven_libc_abi::errno::Errno;
use raven_libc_time::sys::ClockId;
use raven_libc_time::timer::{Action, ITimerSpec, KernelOp, Notify, Now, TimerId, TimerTable};

/// Most live POSIX timers one process may own.
const MAX_TIMERS: usize = 64;

/// One live timer: the table id, the kernel handle and the clock chosen at creation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    id: u64,
    handle: Handle,
    clock: ClockId,
}

/// The table and handle vector protected by [`Registry::lock`].
struct TimerState {
    table: TimerTable,
    handles: Vec<Entry>,
}

impl TimerState {
    fn new() -> Self {
        Self {
            table: TimerTable::new(MAX_TIMERS),
            handles: Vec::new(),
        }
    }

    fn entry(&self, id: u64) -> Option<Entry> {
        self.handles.iter().find(|entry| entry.id == id).copied()
    }

    fn position(&self, id: u64) -> Option<usize> {
        self.handles.iter().position(|entry| entry.id == id)
    }
}

/// The kernel operations the registry needs. The shell implements it over `TIMER_*`; the host
/// model tests drive the registry with a recording backend and forced errors.
pub(crate) trait Backend {
    /// Create the kernel timer object.
    fn create(&self, clock: ClockId) -> Result<Handle, Errno>;
    /// Arm (`initial_ns != 0`) or disarm (`initial_ns == 0`) the kernel timer.
    fn set(&self, handle: Handle, initial_ns: u64, interval_ns: u64) -> Result<(), Errno>;
    /// Close the kernel timer object.
    fn close(&self, handle: Handle) -> Result<(), Errno>;
    /// Register the kernel timer as an expiry event source. The cookie is the timer id.
    fn watch(&self, _handle: Handle, _cookie: u64) -> Result<(), Errno> {
        Ok(())
    }
    /// Drop the expiry registration before the handle is closed.
    fn unwatch(&self, _handle: Handle) {}
    /// Read the timer clock and the monotonic clock for one operation.
    fn now(&self, clock: ClockId) -> Result<Now, Errno>;
}

/// How long a waiter spins before it gives the CPU up to the holder.
const SPIN_LIMIT: u32 = 64;

/// A one-word lock with a bounded spin and a CPU yield, so a preempted holder is scheduled even
/// when the process has more timer threads than CPUs. `Registry::with` holds it across the
/// backend call that keeps the handle alive for the whole operation.
struct Lock {
    held: AtomicBool,
    yield_now: fn(),
}

impl Lock {
    const fn new(yield_now: fn()) -> Self {
        Self {
            held: AtomicBool::new(false),
            yield_now,
        }
    }

    fn acquire(&self) {
        let mut spins = SPIN_LIMIT;
        while self.held.swap(true, Ordering::Acquire) {
            if spins > 0 {
                spins = spins.saturating_sub(1);
                spin_loop();
            } else {
                (self.yield_now)();
            }
        }
    }

    fn release(&self) {
        self.held.store(false, Ordering::Release);
    }
}

/// The process-wide registry. `None` until the first timer call allocates the table.
pub(crate) struct Registry {
    lock: Lock,
    state: UnsafeCell<Option<TimerState>>,
}

// SAFETY: every access to `state` happens inside `Registry::with`, which holds `lock` until the
// closure has returned, so two callers never alias the cell.
unsafe impl Sync for Registry {}

impl Registry {
    /// An empty registry. `yield_now` is the shell's CPU yield used by a contended lock.
    pub(crate) const fn new(yield_now: fn()) -> Self {
        Self {
            lock: Lock::new(yield_now),
            state: UnsafeCell::new(None),
        }
    }

    /// Run `f` with exclusive access to the table and handle vector.
    fn with<T>(&self, f: impl FnOnce(&mut TimerState) -> T) -> T {
        self.lock.acquire();
        // SAFETY: `lock` serialises every access to the cell, including the backend calls that
        // `f` makes, so no other reference to the state exists for the duration.
        let slot = unsafe { &mut *self.state.get() };
        let state = slot.get_or_insert_with(TimerState::new);
        let result = f(state);
        self.lock.release();
        result
    }

    /// Create a timer; returns its id or the error before any kernel object leaks.
    pub(crate) fn create<B: Backend>(
        &self,
        backend: &B,
        clock_id: i32,
        notify: Notify,
    ) -> Result<u64, Errno> {
        self.with(|state| {
            let (id, operation) = state.table.create(clock_id, notify)?;
            let KernelOp::Create { clock } = operation else {
                return Err(Errno::from_generated(EINVAL));
            };
            let handle = match backend.create(clock) {
                Ok(handle) => handle,
                Err(error) => {
                    let _ = state.table.delete(id);
                    return Err(error);
                }
            };
            if !matches!(notify, Notify::None)
                && let Err(error) = backend.watch(handle, id.0)
            {
                let _ = backend.close(handle);
                let _ = state.table.delete(id);
                return Err(error);
            }
            state.handles.push(Entry {
                id: id.0,
                handle,
                clock,
            });
            Ok(id.0)
        })
    }

    /// Arm or disarm a timer. The local model changes only after the kernel accepts the arm; a
    /// rejected arm restores the previous value at the same sampled `now`.
    pub(crate) fn settime<B: Backend>(
        &self,
        backend: &B,
        id: u64,
        absolute: bool,
        new: ITimerSpec,
    ) -> Result<ITimerSpec, Errno> {
        self.with(|state| {
            let entry = state.entry(id).ok_or(Errno::from_generated(EINVAL))?;
            let now = backend.now(entry.clock)?;
            let (old, operation) = state.table.settime(TimerId(id), absolute, new, now)?;
            let KernelOp::Set {
                initial_ns,
                interval_ns,
            } = operation
            else {
                return Err(Errno::from_generated(EINVAL));
            };
            if let Err(error) = backend.set(entry.handle, initial_ns, interval_ns) {
                // The kernel rejected the arm and still holds the previous deadline, so only
                // the local model has to go back to `old`.
                let previous = ITimerSpec {
                    interval: old.interval,
                    value: old.value,
                };
                let _ = state.table.settime(TimerId(id), false, previous, now);
                return Err(error);
            }
            Ok(old)
        })
    }

    /// Read the timer value at the current monotonic time.
    pub(crate) fn gettime<B: Backend>(&self, backend: &B, id: u64) -> Result<ITimerSpec, Errno> {
        self.with(|state| {
            state.entry(id).ok_or(Errno::from_generated(EINVAL))?;
            let now = backend.now(ClockId::Monotonic)?;
            state.table.gettime(TimerId(id), now.mono_ns)
        })
    }

    /// The overrun count of a live timer.
    pub(crate) fn getoverrun(&self, id: u64) -> Result<u32, Errno> {
        self.with(|state| {
            state.entry(id).ok_or(Errno::from_generated(EINVAL))?;
            Ok(state.table.getoverrun(TimerId(id)))
        })
    }

    /// Dispatch one expiry cookie (the timer id) to the model and return its delivery action.
    pub(crate) fn on_event(&self, cookie: u64, now_mono_ns: u64) -> Option<Action> {
        self.with(|state| state.table.on_event(cookie, now_mono_ns))
    }

    /// Delete a timer, close its kernel object and drop the handle.
    pub(crate) fn delete<B: Backend>(&self, backend: &B, id: u64) -> Result<(), Errno> {
        self.with(|state| {
            let index = state.position(id).ok_or(Errno::from_generated(EINVAL))?;
            let entry = state
                .handles
                .get(index)
                .copied()
                .ok_or(Errno::from_generated(EINVAL))?;
            backend.unwatch(entry.handle);
            state.table.delete(TimerId(id))?;
            let _ = backend.close(entry.handle);
            state.handles.remove(index);
            Ok(())
        })
    }
}

#[cfg(test)]
#[path = "timer_registry_ut.rs"]
mod tests;
