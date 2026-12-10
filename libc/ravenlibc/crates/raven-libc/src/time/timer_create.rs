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
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use raven_abi::types::Handle;
use raven_libc_abi::errno::{EAGAIN, EINVAL, Errno};
use raven_libc_abi::signal::{SIGALRM, SIGEV_NONE, SIGEV_SIGNAL, SIGRTMAX};
use raven_libc_abi::structs::{Itimerspec, Sigevent, Sigval, Timespec};
use raven_libc_abi::time::{CLOCK_MONOTONIC, CLOCK_REALTIME, TIMER_ABSTIME};
use raven_libc_sys::sys::{EvqEvent, evq_create, evq_ctl, evq_wait};
use raven_libc_time::sys::ClockId;
use raven_libc_time::timer::{Action, ITimerSpec, Notify, Now};

use super::timer_registry::{Backend, Registry};

fn yield_cpu() {
    let _ = raven_libc_sys::sys::yield_now();
}

static TIMERS: Registry = Registry::new(yield_cpu);

const EVQ_ADD: u32 = 1;
const EVQ_DEL: u32 = 3;
const EVQ_SIGNALED: u32 = 8;
const DELIVERY_EVENTS: usize = 8;

static DELIVERY_QUEUE: AtomicU32 = AtomicU32::new(0);
static DELIVERY_READY: AtomicBool = AtomicBool::new(false);
static DELIVERY_STARTING: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn pthread_create(
        thread: *mut usize,
        attr: *const c_void,
        start: Option<extern "C" fn(*mut c_void) -> *mut c_void>,
        arg: *mut c_void,
    ) -> c_int;
    fn pthread_detach(thread: usize) -> c_int;
}

fn monotonic_ns() -> u64 {
    match raven_libc_sys::sys::clock_get(raven_abi::types::clock::MONOTONIC) {
        Ok(time) => (time.tv_sec.max(0) as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(time.tv_nsec.max(0) as u64),
        Err(_) => 0,
    }
}

/// Raise the configured signal for each delivered timer expiry.
///
/// This is the libc half of the donor `itimer_fire`: the kernel timer is an event-queue source,
/// so one detached thread waits on the queue and queues the signal through the same
/// `sigqueue` path the async-I/O completions use.
extern "C" fn delivery_thread(arg: *mut c_void) -> *mut c_void {
    let queue = Handle(arg as usize as u32);
    let mut events = [EvqEvent::default(); DELIVERY_EVENTS];
    loop {
        let count = match evq_wait(queue, &mut events, 0) {
            Ok(count) => count,
            Err(_) => return ptr::null_mut(),
        };
        let now = monotonic_ns();
        let Some(ready) = events.get(..count) else {
            continue;
        };
        for event in ready {
            if let Some(Action::Signal { signo, value }) = TIMERS.on_event(event.cookie, now) {
                let _ = raven_libc_signal::sigqueue(
                    &raven_libc_signal::SysKernel,
                    crate::process::getpid::getpid(),
                    signo,
                    Sigval {
                        bytes: [value as u64],
                    },
                );
            }
        }
    }
}

fn start_delivery() -> Result<Handle, Errno> {
    let queue = evq_create(0).map_err(sys_error)?;
    let mut thread = 0usize;
    // SAFETY: `delivery_thread` is a valid C entry point and the argument is the queue handle.
    let created = unsafe {
        pthread_create(
            &mut thread,
            ptr::null(),
            Some(delivery_thread),
            queue.0 as usize as *mut c_void,
        )
    };
    if created != 0 {
        let _ = raven_libc_sys::sys::handle_close(queue);
        return Err(Errno::from_generated(EAGAIN));
    }
    // SAFETY: `thread` came from a successful `pthread_create`.
    unsafe {
        let _ = pthread_detach(thread);
    }
    DELIVERY_QUEUE.store(queue.0, Ordering::Release);
    Ok(queue)
}

/// The one process-wide delivery queue, created on the first signal-notifying timer.
fn delivery_queue() -> Result<Handle, Errno> {
    let queue = DELIVERY_QUEUE.load(Ordering::Acquire);
    if DELIVERY_READY.load(Ordering::Acquire) && queue != 0 {
        return Ok(Handle(queue));
    }
    if DELIVERY_STARTING.swap(true, Ordering::AcqRel) {
        while DELIVERY_STARTING.load(Ordering::Acquire) {
            yield_cpu();
        }
        let queue = DELIVERY_QUEUE.load(Ordering::Acquire);
        return if DELIVERY_READY.load(Ordering::Acquire) && queue != 0 {
            Ok(Handle(queue))
        } else {
            Err(Errno::from_generated(EAGAIN))
        };
    }
    let result = start_delivery();
    DELIVERY_READY.store(result.is_ok(), Ordering::Release);
    DELIVERY_STARTING.store(false, Ordering::Release);
    result
}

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

    fn watch(&self, handle: Handle, cookie: u64) -> Result<(), Errno> {
        let queue = delivery_queue()?;
        evq_ctl(queue, EVQ_ADD, handle, EVQ_SIGNALED, cookie).map_err(sys_error)
    }

    fn unwatch(&self, handle: Handle) {
        let queue = DELIVERY_QUEUE.load(Ordering::Acquire);
        if queue != 0 {
            let _ = evq_ctl(Handle(queue), EVQ_DEL, handle, 0, 0);
        }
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
/// A NULL `sigevent` is the POSIX default: `SIGEV_SIGNAL` with `SIGALRM` and an empty value
/// (FreeBSD `kern_ktimer_create`). An explicit `SIGEV_SIGNAL` keeps its signal number and
/// `sigev_value`; `SIGEV_NONE` arms without delivery. The libc does not run a notification
/// function on a thread, so `SIGEV_THREAD`/`SIGEV_THREAD_ID` and unknown modes are `EINVAL`.
fn notify_from(event: *const Sigevent) -> Result<Notify, Errno> {
    // SAFETY: the caller passes NULL or a readable `struct sigevent`.
    let Some(event) = (unsafe { event.as_ref() }) else {
        return Ok(Notify::Signal {
            signo: SIGALRM,
            value: 0,
        });
    };
    let word = event.bytes.get(1).copied().unwrap_or(0);
    let notify = (word >> 32) as i32;
    match notify {
        SIGEV_NONE => Ok(Notify::None),
        SIGEV_SIGNAL => {
            let signo = word as i32;
            if !(1..=SIGRTMAX).contains(&signo) {
                return Err(Errno::from_generated(EINVAL));
            }
            Ok(Notify::Signal {
                signo,
                value: event.bytes.first().copied().unwrap_or(0) as i64,
            })
        }
        _ => Err(Errno::from_generated(EINVAL)),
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
