// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Event-queue, timer and user-event system calls.

use alloc::sync::Arc;
use core::mem::size_of;

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, Rights, clock};
use raven_usercopy::UserSlice;

use crate::event::{self, EventQueue, Timer, UserEvent};
use crate::process::{self, handle::Object};
use crate::syscall::SyscallFrame;
use crate::time;
use crate::usercopy::copy_to_user;

const ADD: u32 = 1;
const MOD: u32 = 2;
const DEL: u32 = 3;
const MAX_TIMERS: u32 = 1024;

/// Maximum ready records staged before one copyout block.
///
/// The bound keeps the staging buffer small (32 * 16 bytes) and matches the donor
/// `kqueue_scan` shape: a bounded batch is scanned, then handed to the copyout in order.
const EVENT_STAGE_MAX: usize = 32;

/// User-visible event record. Its layout is fixed by the ABI syscall documentation.
#[repr(C)]
#[derive(Clone, Copy)]
struct EvqEvent {
    cookie: u64,
    events: u32,
    pad: u32,
}

const EMPTY_EVENT: EvqEvent = EvqEvent {
    cookie: 0,
    events: 0,
    pad: 0,
};

/// Dispatch an S26 syscall.
pub fn dispatch(call: Syscall, frame: &SyscallFrame) -> Result<usize, Errno> {
    match call {
        Syscall::EVQ_CREATE => create_queue(frame),
        Syscall::EVQ_CTL => ctl(frame),
        Syscall::EVQ_WAIT => wait(frame),
        Syscall::TIMER_CREATE => create_timer(frame),
        Syscall::EVENT_CREATE => create_event(frame),
        Syscall::EVENT_SIGNAL => signal(frame),
        Syscall::TIMER_SET => timer_set(frame),
        _ => Err(Errno::ENOSYS),
    }
}

fn create_queue(frame: &SyscallFrame) -> Result<usize, Errno> {
    if frame.rdi != 0 {
        return Err(Errno::EINVAL);
    }
    let process = process::current().ok_or(Errno::ESRCH)?;
    let rights = Rights::READ.union(Rights::WRITE).union(Rights::DUP);
    let queue = Arc::new(EventQueue::new(process.id));
    event::register_queue(&queue)?;
    Ok(process
        .handles
        .lock()
        .insert(Object::EventQueue(queue), rights)?
        .0 as usize)
}

fn create_timer(frame: &SyscallFrame) -> Result<usize, Errno> {
    if frame.rdi != u64::from(clock::MONOTONIC) || frame.rsi != 0 {
        return Err(Errno::EINVAL);
    }
    let process = process::current().ok_or(Errno::ESRCH)?;
    let rights = Rights::READ
        .union(Rights::WRITE)
        .union(Rights::DUP)
        .union(Rights::TRANSFER);
    let _prior = process
        .timer_count
        .fetch_update(
            core::sync::atomic::Ordering::AcqRel,
            core::sync::atomic::Ordering::Acquire,
            |count| (count < MAX_TIMERS).then_some(count.saturating_add(1)),
        )
        .map_err(|_| Errno::ENOSPC)?;
    let timer = Arc::new(Timer::new(Arc::clone(&process.timer_count)));
    let inserted = process.handles.lock().insert(Object::Timer(timer), rights);
    Ok(inserted?.0 as usize)
}

fn create_event(frame: &SyscallFrame) -> Result<usize, Errno> {
    if frame.rdi != 0 {
        return Err(Errno::EINVAL);
    }
    let process = process::current().ok_or(Errno::ESRCH)?;
    let rights = Rights::READ
        .union(Rights::SIGNAL)
        .union(Rights::DUP)
        .union(Rights::TRANSFER);
    Ok(process
        .handles
        .lock()
        .insert(Object::UserEvent(Arc::new(UserEvent::new())), rights)?
        .0 as usize)
}

fn ctl(frame: &SyscallFrame) -> Result<usize, Errno> {
    let queue_handle = checked_handle(frame.rdi)?;
    let source = checked_handle(frame.rdx)?;
    let events = u32::try_from(frame.r10).map_err(|_| Errno::EINVAL)?;
    let process = process::current().ok_or(Errno::ESRCH)?;
    let queue = queue_from_handle(&process, queue_handle, Rights::WRITE)?;
    let operation = u32::try_from(frame.rsi).map_err(|_| Errno::EINVAL)?;
    let spec = match operation {
        ADD | MOD => Some(event::source_spec(&process, source)?),
        DEL if events == 0 && frame.r8 == 0 => None,
        _ => return Err(Errno::EINVAL),
    };
    let result = {
        let mut state = queue.state.lock();
        match operation {
            ADD => state.add(source.0, events, frame.r8),
            MOD => state.modify(source.0, events, frame.r8),
            DEL => state.delete(source.0),
            _ => return Err(Errno::EINVAL),
        }
    };
    result.map_err(|error| match error {
        crate::event::evq_core::Error::Full => Errno::ENOSPC,
        crate::event::evq_core::Error::Exists => Errno::EEXIST,
        crate::event::evq_core::Error::Missing => Errno::ENOENT,
        crate::event::evq_core::Error::InvalidMask => Errno::EINVAL,
    })?;
    match operation {
        ADD | MOD => event::register_watch(&process, &queue, &spec.ok_or(Errno::EINVAL)?, source),
        DEL => event::remove_watch(&queue, source),
        _ => {}
    }
    Ok(0)
}

fn wait(frame: &SyscallFrame) -> Result<usize, Errno> {
    let base = event::wait_counters();
    let result = wait_inner(frame);
    let process = process::current().map_or(0, |process| process.id);
    event::report_wait(process, base);
    result
}

fn wait_inner(frame: &SyscallFrame) -> Result<usize, Errno> {
    let queue_handle = checked_handle(frame.rdi)?;
    let max = usize::try_from(frame.rdx).map_err(|_| Errno::EINVAL)?;
    if max == 0 {
        return Ok(0);
    }
    let bytes = max
        .checked_mul(size_of::<EvqEvent>())
        .ok_or(Errno::EINVAL)?;
    let destination = UserSlice::new(frame.rsi, u64::try_from(bytes).map_err(|_| Errno::EINVAL)?)?;
    let process = process::current().ok_or(Errno::ESRCH)?;
    let queue = queue_from_handle(&process, queue_handle, Rights::READ)?;
    let deadline = (frame.r10 != 0).then(|| time::now_ns().saturating_add(frame.r10));
    let stage_limit = max.min(EVENT_STAGE_MAX);
    let mut ready = collect_ready(&queue, &process, stage_limit);
    if ready.is_empty() {
        if queue
            .waiting
            .compare_exchange(
                false,
                true,
                core::sync::atomic::Ordering::AcqRel,
                core::sync::atomic::Ordering::Acquire,
            )
            .is_err()
        {
            return Err(Errno::EBUSY);
        }
        let wait_result = loop {
            let remaining = deadline.map_or(0, |deadline| deadline.saturating_sub(time::now_ns()));
            if deadline.is_some() && remaining == 0 {
                break Ok(());
            }
            let status = match wait_once(&queue, &process, remaining) {
                Ok(status) => status,
                Err(error) => break Err(error),
            };
            if status == Errno::ETIMEDOUT.to_ret() {
                break Ok(());
            }
            ready = collect_ready(&queue, &process, stage_limit);
            if !ready.is_empty() {
                break Ok(());
            }
        };
        queue
            .waiting
            .store(false, core::sync::atomic::Ordering::Release);
        wait_result?;
    }
    let mut count = 0usize;
    let mut copies = 0usize;
    let record_size = size_of::<EvqEvent>();
    // Stage one bounded batch at a time and hand it to one copyout. The scan never asks for more
    // than `EVENT_STAGE_MAX` records, so a hostile `max` cannot size the kernel result vector.
    // If a block faults, fall back to the record-by-record copy so the delivered prefix and the
    // EFAULT boundary stay exactly as the S916 contract: records already copied are consumed,
    // the faulting record and the rest are left in kernel state. This mirrors the donor
    // `kqueue_scan` batch followed by `kevent` copyout.
    let mut staged = [EMPTY_EVENT; EVENT_STAGE_MAX];
    loop {
        if ready.is_empty() {
            break;
        }
        for (slot, item) in staged.iter_mut().zip(&ready) {
            *slot = EvqEvent {
                cookie: item.ready.cookie,
                events: item.ready.events,
                pad: 0,
            };
        }
        let offset = count.checked_mul(record_size).ok_or(Errno::EINVAL)?;
        let address = frame
            .rsi
            .checked_add(u64::try_from(offset).map_err(|_| Errno::EINVAL)?)
            .ok_or(Errno::EFAULT)?;
        let bytes = ready.len().checked_mul(record_size).ok_or(Errno::EINVAL)?;
        let length = u64::try_from(bytes).map_err(|_| Errno::EINVAL)?;
        event::note_copy(bytes);
        copies = copies.saturating_add(1);
        // SAFETY: `staged` is a live array of `repr(C)` values and the slice covers exactly the
        // initialized prefix `ready.len() * size_of::<EvqEvent>()`.
        let source = unsafe { core::slice::from_raw_parts(staged.as_ptr().cast::<u8>(), bytes) };
        if copy_to_user(UserSlice::new(address, length)?, source).is_ok() {
            for item in &ready {
                consume_source(&process, &queue, Handle(item.key));
            }
            count = count.saturating_add(ready.len());
        } else {
            for (index, item) in ready.iter().enumerate() {
                let item_offset = count
                    .checked_add(index)
                    .and_then(|record| record.checked_mul(record_size))
                    .ok_or(Errno::EINVAL)?;
                let item_address = frame
                    .rsi
                    .checked_add(u64::try_from(item_offset).map_err(|_| Errno::EINVAL)?)
                    .ok_or(Errno::EFAULT)?;
                let slot = UserSlice::new(
                    item_address,
                    u64::try_from(record_size).map_err(|_| Errno::EINVAL)?,
                )?;
                event::note_copy(record_size);
                copies = copies.saturating_add(1);
                let record = staged.get(index).ok_or(Errno::EINVAL)?;
                // SAFETY: `record` is a live `repr(C)` value and `slot` covers its bytes.
                let source = unsafe {
                    core::slice::from_raw_parts(
                        (record as *const EvqEvent).cast::<u8>(),
                        record_size,
                    )
                };
                copy_to_user(slot, source)?;
                consume_source(&process, &queue, Handle(item.key));
                count = count.saturating_add(1);
            }
        }
        if count >= max {
            break;
        }
        ready = collect_ready(
            &queue,
            &process,
            max.saturating_sub(count).min(EVENT_STAGE_MAX),
        );
    }
    if small_paths_trace() {
        crate::kprintln!("s935-event: max={max} delivered={count} copies={copies}");
    }
    let _ = destination;
    Ok(count)
}

/// `s935-trace` boot flag: print per-wait event staging counters for the qtest measurement.
fn small_paths_trace() -> bool {
    crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| {
            token == "s935-trace"
                || token
                    .strip_prefix("s935-trace")
                    .is_some_and(|rest| rest.starts_with('='))
        })
}

/// Atomically re-check readiness under the wait-queue lock before publishing one waiter.
///
/// A source that transitions before this function takes the wait lock queues its membership and
/// is returned by the caller's next `collect_sources`; a source that transitions afterwards sees
/// the published waiter and sets its scheduler pending-wake bit. Therefore neither ordering can
/// lose a wakeup, and only activations are probed.
fn wait_once(
    queue: &Arc<EventQueue>,
    process: &Arc<process::Process>,
    timeout_ns: u64,
) -> Result<isize, Errno> {
    let thread_id = crate::sched::current_thread()
        .map(|thread| thread.id)
        .ok_or(Errno::ESRCH)?;
    let token = crate::sched::begin_block_interruptible()?;
    if crate::sched::take_kick() {
        crate::sched::end_block(token);
        return Err(Errno::EINTR);
    }
    if timeout_ns != 0 {
        crate::sched::add_sleep(
            token,
            time::now_ns().saturating_add(timeout_ns),
            Errno::ETIMEDOUT.to_ret(),
        );
    }
    let table = process.handles.lock();
    event::note_collect_lock();
    let queued = queue.waiters.enqueue_if(process.id, 0, || {
        Ok(!queue
            .state
            .lock()
            .has_ready(|raw| event::readiness_locked(&table, Handle(raw))))
    });
    drop(table);
    match queued {
        Ok(true) => {
            let status = crate::sched::block_current();
            let kicked = crate::sched::take_kick();
            queue.waiters.remove(process.id, 0, thread_id);
            crate::sched::end_block(token);
            if status == Errno::EINTR.to_ret() || kicked {
                Err(Errno::EINTR)
            } else {
                Ok(status)
            }
        }
        Ok(false) => {
            crate::sched::end_block(token);
            Ok(0)
        }
        Err(error) => {
            crate::sched::end_block(token);
            Err(error)
        }
    }
}

fn collect_ready(
    queue: &Arc<EventQueue>,
    process: &Arc<process::Process>,
    max: usize,
) -> alloc::vec::Vec<crate::event::evq_core::Delivery> {
    let table = process.handles.lock();
    event::note_collect_lock();
    queue.state.lock().collect_sources(max, |raw| {
        event::note_collect_probe();
        event::readiness_locked(&table, Handle(raw))
    })
}

fn signal(frame: &SyscallFrame) -> Result<usize, Errno> {
    let handle = checked_handle(frame.rdi)?;
    let process = process::current().ok_or(Errno::ESRCH)?;
    let event = match process.handles.lock().get(handle, Rights::SIGNAL)? {
        Object::UserEvent(event) => Arc::clone(event),
        _ => return Err(Errno::EBADF),
    };
    let _ = frame.rsi;
    let _ = event.signal();
    // Donor `selnotify`: wake only the queues registered for this source object. This is process
    // context, so it may evaluate the live level; the timer interrupt uses `notify_timers`.
    event::notify_event(&event);
    Ok(0)
}

fn timer_set(frame: &SyscallFrame) -> Result<usize, Errno> {
    let handle = checked_handle(frame.rdi)?;
    let process = process::current().ok_or(Errno::ESRCH)?;
    let timer = match process.handles.lock().get(handle, Rights::WRITE)? {
        Object::Timer(timer) => Arc::clone(timer),
        _ => return Err(Errno::EBADF),
    };
    timer.set(time::now_ns(), frame.rsi, frame.rdx);
    event::reschedule_timer(&timer);
    Ok(0)
}

fn checked_handle(raw: u64) -> Result<Handle, Errno> {
    Ok(Handle(u32::try_from(raw).map_err(|_| Errno::EBADF)?))
}

fn queue_from_handle(
    process: &Arc<process::Process>,
    handle: Handle,
    right: Rights,
) -> Result<Arc<EventQueue>, Errno> {
    match process.handles.lock().get(handle, right)? {
        Object::EventQueue(queue) => Ok(Arc::clone(queue)),
        _ => Err(Errno::EBADF),
    }
}

/// Consume the source level only after its record reached user memory.
///
/// Timer readiness is a predicate (`peek`) during the scan; the period is consumed here, exactly
/// once per delivered record.  Irq readiness is level-triggered and consumed by `IRQ_WAIT`.
fn consume_source(process: &Arc<process::Process>, queue: &Arc<EventQueue>, handle: Handle) {
    let timer = {
        let table = process.handles.lock();
        match table.get(handle, Rights::READ) {
            Ok(Object::Timer(timer)) => Some(Arc::clone(timer)),
            Ok(Object::UserEvent(event)) => {
                // Interlock acknowledgement with source notification: a signal
                // after take() must activate this registration with cleared edge
                // history, not be filtered by the delivered pulse's seen bit.
                let mut state = queue.state.lock();
                let _ = event.take();
                state.acknowledge(handle.0, event::SIGNALED);
                None
            }
            _ => None,
        }
    };
    if let Some(timer) = timer {
        let _ = timer.consume(time::now_ns());
        // The period advanced: re-arm this timer's watchers to the next deadline so an already
        // delivered expiry is not revisited on every tick.
        event::reschedule_timer(&timer);
    }
}
