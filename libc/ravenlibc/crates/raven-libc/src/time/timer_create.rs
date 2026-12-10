// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! POSIX per-process timers over the kernel `TIMER_CREATE`/`TIMER_SET` interfaces.
//!
//! The table, the kernel handles and the timer clocks live in [`Registry`], which excludes
//! concurrent create/arm/disarm/delete/gettime calls. The kernel `TIMER_SET` takes a relative
//! delay and has no realtime clock of its own, so every timer is a monotonic kernel timer while
//! the clock chosen at `timer_create` is kept for the absolute-arm conversion.

use core::ffi::{c_int, c_void};

use raven_abi::types::Handle;
use raven_libc_abi::errno::{EINVAL, Errno};
use raven_libc_abi::signal::SIGEV_NONE;
use raven_libc_abi::structs::{Itimerspec, Sigevent, Timespec};
use raven_libc_abi::time::{CLOCK_MONOTONIC, CLOCK_REALTIME, TIMER_ABSTIME};
use raven_libc_time::sys::ClockId;
use raven_libc_time::timer::{ITimerSpec, Notify, Now};

use super::timer_registry::{Backend, Registry};

fn yield_cpu() {
    let _ = raven_libc_sys::sys::yield_now();
}

static TIMERS: Registry = Registry::new(yield_cpu);

/// The shell's timer backend: kernel `TIMER_*` and the two clocks.
struct KernelBackend;

fn sys_error(error: raven_abi::errno::Errno) -> Errno {
    Errno(error.0 as u16)
}

fn to_ns(value: &Timespec) -> u64 {
    if value.tv_sec < 0 {
        return 0;
    }
    (value.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(value.tv_nsec.max(0) as u64)
}

fn clock_of(clock: ClockId) -> i32 {
    match clock {
        ClockId::Realtime => CLOCK_REALTIME,
        ClockId::Monotonic => CLOCK_MONOTONIC,
    }
}

impl Backend for KernelBackend {
    fn create(&self, _clock: ClockId) -> Result<Handle, Errno> {
        // The kernel exposes one monotonic timer object; the timer's own clock is kept for the
        // absolute-arm conversion (see `settime`).
        raven_libc_sys::sys::timer_create(raven_abi::types::clock::MONOTONIC, 0).map_err(sys_error)
    }

    fn set(&self, handle: Handle, initial_ns: u64, interval_ns: u64) -> Result<(), Errno> {
        raven_libc_sys::sys::timer_set(handle, initial_ns, interval_ns).map_err(sys_error)
    }

    fn close(&self, handle: Handle) -> Result<(), Errno> {
        raven_libc_sys::sys::handle_close(handle).map_err(sys_error)
    }

    fn now(&self, clock: ClockId) -> Result<Now, Errno> {
        let mono = raven_libc_time::clock::clock_gettime(&super::sys::ShellTime, CLOCK_MONOTONIC)?;
        let clock_value =
            raven_libc_time::clock::clock_gettime(&super::sys::ShellTime, clock_of(clock))?;
        Ok(Now {
            clock: clock_value,
            mono_ns: to_ns(&mono),
        })
    }
}

fn fail(error: Errno) -> c_int {
    crate::ffi::errno::set(error);
    -1
}

fn decode(timer: *mut c_void) -> u64 {
    timer as usize as u64
}

/// Decode the caller's notification request.
///
/// Only `SIGEV_NONE` needs no expiry delivery. The libc has no signal or thread delivery path
/// for a POSIX timer, so every other mode, and the POSIX NULL default (`SIGEV_SIGNAL` with
/// `SIGALRM`), is refused instead of reporting a working timer that never notifies.
fn notify_from(event: *const Sigevent) -> Result<Notify, Errno> {
    if event.is_null() {
        return Err(Errno::from_generated(EINVAL));
    }
    // SAFETY: the caller passes a readable `struct sigevent`.
    let bytes = unsafe { (*event).bytes };
    let notify = (bytes.get(1).copied().unwrap_or(0) >> 32) as i32;
    if notify == SIGEV_NONE {
        Ok(Notify::None)
    } else {
        Err(Errno::from_generated(EINVAL))
    }
}

fn spec_from(value: &Itimerspec) -> ITimerSpec {
    ITimerSpec {
        interval: value.it_interval,
        value: value.it_value,
    }
}

/// `timer_create`.
///
/// # Safety
/// `event` is NULL or readable; `timer_id` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn timer_create(
    clock_id: i32,
    event: *const Sigevent,
    timer_id: *mut *mut c_void,
) -> c_int {
    if timer_id.is_null() {
        return fail(Errno::from_generated(EINVAL));
    }
    let notify = match notify_from(event) {
        Ok(notify) => notify,
        Err(error) => return fail(error),
    };
    let id = match TIMERS.create(&KernelBackend, clock_id, notify) {
        Ok(id) => id,
        Err(error) => return fail(error),
    };
    // SAFETY: the caller's writable timer_t slot.
    unsafe { *timer_id = id as usize as *mut c_void };
    0
}

/// `timer_delete`.
///
/// # Safety
/// `timer` is a timer_t returned by `timer_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn timer_delete(timer: *mut c_void) -> c_int {
    match TIMERS.delete(&KernelBackend, decode(timer)) {
        Ok(()) => 0,
        Err(error) => fail(error),
    }
}

/// `timer_settime`.
///
/// # Safety
/// `new_value` is readable; `old_value` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn timer_settime(
    timer: *mut c_void,
    flags: c_int,
    new_value: *const Itimerspec,
    old_value: *mut Itimerspec,
) -> c_int {
    if new_value.is_null() {
        return fail(Errno::from_generated(EINVAL));
    }
    // SAFETY: the caller's readable itimerspec.
    let new = unsafe { *new_value };
    let old = match TIMERS.settime(
        &KernelBackend,
        decode(timer),
        flags & TIMER_ABSTIME != 0,
        spec_from(&new),
    ) {
        Ok(old) => old,
        Err(error) => return fail(error),
    };
    if !old_value.is_null() {
        // SAFETY: the caller's writable itimerspec.
        unsafe {
            *old_value = Itimerspec {
                it_interval: old.interval,
                it_value: old.value,
            };
        }
    }
    0
}

/// `timer_gettime`.
///
/// # Safety
/// `value` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn timer_gettime(timer: *mut c_void, value: *mut Itimerspec) -> c_int {
    if value.is_null() {
        return fail(Errno::from_generated(EINVAL));
    }
    let spec = match TIMERS.gettime(&KernelBackend, decode(timer)) {
        Ok(spec) => spec,
        Err(error) => return fail(error),
    };
    // SAFETY: the caller's writable itimerspec.
    unsafe {
        *value = Itimerspec {
            it_interval: spec.interval,
            it_value: spec.value,
        };
    }
    0
}

/// `timer_getoverrun` body.
///
/// # Safety
/// `timer` is a live timer_t.
pub(crate) unsafe fn timer_getoverrun_impl(timer: *mut c_void) -> c_int {
    match TIMERS.getoverrun(decode(timer)) {
        Ok(count) => i32::try_from(count).unwrap_or(i32::MAX),
        Err(error) => fail(error),
    }
}

#[cfg(test)]
#[path = "timer_create_ut.rs"]
mod tests;
