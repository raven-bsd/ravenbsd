// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mq_notify`: register or drop a queue notification and deliver it on a queue transition.
//!
//! The registration is one record in the shared queue header, so it is exclusive across all
//! opens and processes. A sender that enqueues a message and a receiver that leaves a message
//! behind consume the registration and signal the registering process; `SIGEV_NONE` consumes
//! the registration without a signal, exactly like the donor's `mqueue_send_notification`.

use core::ffi::{c_int, c_void};

use raven_libc_abi::signal::SIGEV_SIGNAL;
use raven_libc_abi::structs::{Sigevent, Sigval};
use raven_libc_ipc::aio;
use raven_libc_ipc::mqueue;
use raven_libc_proc::backend::ProcBackend;
use raven_libc_signal::kernel::SysKernel;
use raven_libc_signal::send::sigqueue;

use super::__raven_va_mq_open::state;
use super::__raven_va_mq_open::{checked_queue, platform_fail};
use super::fail;

/// Deliver one fired notification to the registering process.
///
/// FreeBSD `mqueue_send_notification` sends `SI_MESGQ` with `sigev_value`; Raven's procd
/// signal record carries the value and the process target, and stamps its own `si_code`
/// (`SI_QUEUE`). A failed delivery is not reported to the queue operation: the registration is
/// one-shot and has already been consumed.
pub(crate) fn deliver(notification: &state::Notification) {
    if notification.notify != SIGEV_SIGNAL {
        return;
    }
    let value = Sigval {
        bytes: [notification.value],
    };
    let _ = sigqueue(&SysKernel, notification.pid, notification.signo, value);
}

/// `mq_notify`.
///
/// # Safety
/// `notification` is NULL or points to a readable `struct sigevent`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_notify(mqd: c_int, notification: *const c_void) -> c_int {
    let description = match checked_queue(mqd) {
        Ok(description) => description,
        Err(error) => return platform_fail(error),
    };
    let event = if notification.is_null() {
        None
    } else {
        // SAFETY: the caller passes a readable `struct sigevent`; the unaligned read accepts
        // any caller alignment.
        let sigevent = unsafe { core::ptr::read_unaligned(notification.cast::<Sigevent>()) };
        let notify = aio::event_notify(&sigevent);
        let signo = aio::event_signo(&sigevent);
        if let Err(error) = mqueue::validate_notify(notify, signo) {
            return fail(error);
        }
        Some(state::Event {
            notify,
            signo,
            value: aio::event_value(&sigevent).bytes[0],
        })
    };
    match state::notify(
        crate::ffi::platform::global(),
        &description,
        crate::ffi::procbackend::backend().getpid(),
        event,
    ) {
        Ok(notification) => {
            if let Some(notification) = notification {
                deliver(&notification);
            }
            0
        }
        Err(error) => platform_fail(error),
    }
}
