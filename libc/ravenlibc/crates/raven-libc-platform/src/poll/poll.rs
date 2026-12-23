// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `poll` over a per-thread cached EVQ.

use alloc::vec::Vec;

use raven_abi::errno::Errno;
#[cfg(target_arch = "aarch64")]
use raven_abi::layout::aarch64::{USER_END, USER_MIN};
#[cfg(target_arch = "x86_64")]
use raven_abi::layout::x86_64::{USER_END, USER_MIN};
use raven_abi::types::{Handle, Rights};
use raven_libc_abi::poll::{POLLERR, POLLHUP, POLLIN, POLLNVAL, POLLOUT, POLLPRI};
use raven_libc_abi::structs::Pollfd;
use raven_libc_sys::sys::EvqEvent;
use raven_proto_net::socket::{READY_ERROR, READY_HUP, READY_READABLE, READY_WRITABLE};
use raven_proto_net::{Call, Response, SocketRequest};

use crate::backend::SysBackend;
use crate::fd::ofd::{OfdKind, OfdRef};
use crate::lock::Lock;
use crate::platform::Platform;
use crate::poll::{EV_HUP, EV_READABLE, EV_SIGNALED, EV_WRITABLE, MAX_POLL_FDS};

const EVQ_ADD: u32 = 1;
const EVQ_DEL: u32 = 3;

/// Check a caller byte range before the shell turns a user pointer into a slice.
///
/// The shell runs in user mode and has no page-fault fixup, so it cannot copy in a bad pointer the
/// way the kernel's `copy_from_user` does. This applies the predicate the kernel's `UserSlice::new`
/// uses before it copies: the range starts inside the user window, does not overflow, and a
/// non-empty range ends before `USER_END`. A pointer outside the window can never be a valid
/// `poll`/`ppoll` argument, so it fails with `EFAULT` instead of faulting.
pub fn validate_user_range(address: u64, length: u64) -> Result<(), Errno> {
    if !(USER_MIN..=USER_END).contains(&address) {
        return Err(Errno::EFAULT);
    }
    let Some(end) = address.checked_add(length) else {
        return Err(Errno::EFAULT);
    };
    if end > USER_END || (length != 0 && address >= USER_END) {
        return Err(Errno::EFAULT);
    }
    Ok(())
}

/// One event-queue registration and every `pollfd` entry that names the same source.
struct Registration<'a, B: SysBackend, L: Lock> {
    reference: OfdRef<'a, B, L>,
    events: u32,
    /// Slice of the shared entry index vector owned by this registration.
    entry_start: usize,
    entry_len: usize,
    /// A scheme socket answers the live `Call::Poll` query; kernel-backed sources do not.
    scheme: bool,
    /// Only live terminals without an input event need timed polling.
    tty_retry: bool,
    tty_event: Option<TtyEvent<'a, B>>,
}

/// One client duplicate for the duration of a poll, including retries. The
/// provider owns the signal handle until the last close of the open file.
struct TtyEvent<'a, B: SysBackend> {
    backend: &'a B,
    handle: Handle,
}

impl<'a, B: SysBackend> TtyEvent<'a, B> {
    fn subscribe(backend: &'a B, file: Handle) -> Result<Self, Errno> {
        let mut reply = [0; 8];
        backend.call(file, raven_proto_tty::INPUT_EVENT, &mut reply)?;
        let [a, b, c, d, e, f, g, h] = reply;
        if u32::from_le_bytes([e, f, g, h]) != Rights::READ.bits() {
            return Err(Errno::EPROTO);
        }
        Ok(Self {
            backend,
            handle: Handle(u32::from_le_bytes([a, b, c, d])),
        })
    }
}

impl<B: SysBackend> Drop for TtyEvent<'_, B> {
    fn drop(&mut self) {
        let _ = self.backend.handle_close(self.handle);
    }
}

impl<B: SysBackend, L: Lock> Registration<'_, B, L> {
    fn source(&self) -> Handle {
        self.tty_event
            .as_ref()
            .map_or_else(|| self.reference.poll_handle(), |event| event.handle)
    }

    /// The `pollfd` positions that named this source.
    fn entries<'e>(&self, all: &'e [usize]) -> &'e [usize] {
        all.get(self.entry_start..self.entry_start.saturating_add(self.entry_len))
            .unwrap_or(&[])
    }
}

/// One eligible `pollfd` before duplicate handles are grouped.
struct Candidate<'a, B: SysBackend, L: Lock> {
    handle: Handle,
    entry: usize,
    wanted: u32,
    scheme: bool,
    reference: Option<OfdRef<'a, B, L>>,
}

/// `poll`.
pub fn poll<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fds: &mut [Pollfd],
    timeout_ms: i32,
) -> Result<usize, Errno> {
    // FreeBSD converts the millisecond timeout to a `timespec`; any other negative value leaves
    // a negative `tv_nsec`, which `kern_poll_kfds` rejects with EINVAL. `-1` alone is infinite.
    if timeout_ms < -1 {
        return Err(Errno::EINVAL);
    }
    if fds.len() > MAX_POLL_FDS {
        return Err(Errno::EINVAL);
    }
    let mut ready = 0usize;
    let mut candidates: Vec<Candidate<'_, B, L>> = Vec::new();
    for (index, entry) in fds.iter_mut().enumerate() {
        entry.revents = 0;
        if entry.fd < 0 {
            continue;
        }
        let reference = match platform.get(entry.fd) {
            Ok(reference) => reference,
            Err(_) => {
                entry.revents = POLLNVAL as i16;
                ready = ready.saturating_add(1);
                continue;
            }
        };
        let view = reference.view();
        let events = i32::from(entry.events);
        match view.kind() {
            OfdKind::File | OfdKind::Dir => {
                let mask = events & (POLLIN | POLLOUT | POLLPRI | POLLERR);
                if mask != 0 {
                    entry.revents = mask as i16;
                    ready = ready.saturating_add(1);
                }
            }
            OfdKind::Tty
            | OfdKind::Pipe
            | OfdKind::Socket
            | OfdKind::EventFd
            | OfdKind::Timer
            | OfdKind::Unknown => {
                let mut wanted = 0u32;
                if events & (POLLIN | POLLPRI) != 0 {
                    wanted |= EV_READABLE;
                }
                if events & POLLOUT != 0 {
                    wanted |= EV_WRITABLE;
                }
                // An entry that asks for nothing is not ready; it used to count as ready and
                // made a caller with an idle `pollfd` spin.
                if wanted == 0 {
                    continue;
                }
                let scheme = view.poll_signaled();
                if scheme || matches!(view.kind(), OfdKind::EventFd | OfdKind::Timer) {
                    // A scheme-backed socket reports through its attached notification event;
                    // an eventfd/timerfd reports through its kernel event handle, whose
                    // readiness bit is EV_SIGNALED.
                    wanted |= EV_SIGNALED;
                }
                candidates.push(Candidate {
                    handle: view.poll_handle(),
                    entry: index,
                    wanted: wanted | EV_HUP,
                    scheme,
                    reference: Some(reference),
                });
            }
            OfdKind::Epoll | OfdKind::ProcessFd => {
                entry.revents = POLLNVAL as i16;
                ready = ready.saturating_add(1);
            }
        }
    }
    // FreeBSD pollscan sets revents for every descriptor before `kern_poll_kfds` decides
    // whether to wait, so a regular-file or POLLNVAL verdict from this pass must not stop the
    // scan before the remaining descriptors have reported their current level.
    let pre_ready = ready;
    // Group the eligible entries by the pinned handle in one sort instead of searching the
    // growing registration vector; the entry positions stay in one shared vector.
    candidates.sort_by_key(|candidate| candidate.handle.0);
    let mut registrations: Vec<Registration<'_, B, L>> = Vec::new();
    let mut entry_indices: Vec<usize> = Vec::new();
    let mut candidates = candidates.into_iter().peekable();
    while let Some(mut first) = candidates.next() {
        let handle = first.handle;
        let mut events = first.wanted;
        let entry_start = entry_indices.len();
        entry_indices.push(first.entry);
        while let Some(next) = candidates.peek() {
            if next.handle != handle {
                break;
            }
            let Some(next) = candidates.next() else {
                break;
            };
            events |= next.wanted;
            entry_indices.push(next.entry);
        }
        let Some(reference) = first.reference.take() else {
            continue;
        };
        registrations.push(Registration {
            reference,
            events,
            entry_start,
            entry_len: entry_indices.len().saturating_sub(entry_start),
            scheme: first.scheme,
            tty_retry: false,
            tty_event: None,
        });
    }

    // Scan live readiness before sleeping. A scheme socket's current level via `Call::Poll`
    // and a terminal endpoint's level via `GET_READY` are the truth; the event registration
    // below is only the wake hint. This also covers data that arrived between the last read and
    // this poll.
    let backend = platform.backend();
    let deadline = if timeout_ms < 0 {
        None
    } else {
        let timeout_ns = u64::try_from(timeout_ms)
            .unwrap_or(0)
            .saturating_mul(1_000_000);
        Some(monotonic_ns(backend).saturating_add(timeout_ns))
    };
    let mut events = [EvqEvent::default(); MAX_POLL_FDS];
    let mut attempt = 0usize;
    // POSIX: a zero timeout is a non-blocking level query, not "no readiness". Allow the first
    // wait to run with a zero timeout so the current level is read; later iterations honor the
    // deadline.
    let mut first_wait = true;
    loop {
        let mut ready = pre_ready;
        // Check the level first: nonblocking and already-ready polls never need
        // a subscription. A console without GET_READY keeps its kernel source.
        for registration in &mut registrations {
            if registration.reference.kind() != OfdKind::Tty {
                continue;
            }
            let handle = registration.reference.handle();
            let bits = match tty_readiness(backend, handle) {
                Ok(bits) => bits,
                Err(Errno::EINTR) => return Err(Errno::EINTR),
                Err(error) if registration.tty_event.is_some() => return Err(error),
                Err(_) => continue,
            };
            registration.tty_retry = registration.tty_event.is_none();
            ready = ready.saturating_add(apply_bits(registration, &entry_indices, fds, bits));
        }
        for registration in &registrations {
            if !registration.scheme {
                continue;
            }
            // K409: the attached event is only the wake hint. The live level query must go to
            // the socket's data handle, not `poll_handle()` (which becomes the event once
            // attached), or a POLLOUT-only request never sees the socket's writable level.
            let Some(bits) = live_bits(backend, registration.reference.handle()) else {
                continue;
            };
            ready = ready.saturating_add(apply_bits(registration, &entry_indices, fds, bits));
        }
        // A live tty/scheme verdict keeps the old immediate return. When the build pass already
        // had a ready entry, the remaining kernel-backed sources still need one non-blocking
        // collection pass before the call returns.
        if ready > 0 && pre_ready == 0 {
            return Ok(ready);
        }
        if registrations.is_empty() {
            if ready > 0 {
                return Ok(ready);
            }
            // POSIX: with no descriptors nothing can become ready, so poll waits for the
            // timeout (or a signal). FreeBSD `sys/kern/sys_generic.c:kern_poll` still sleeps on
            // the caller's timeout with an empty set; NetBSD `sys/kern/sys_select.c` does the
            // same. The event queue already owns the bounded wait and the interruptible block,
            // so one wait replaces an ad-hoc sleep loop.
            if timeout_ms <= 0 {
                // A zero timeout is a level query. The existing ppoll/select contract with a
                // NULL timeout also returns at once; only a finite timeout waits for the
                // deadline (the measured defect).
                return Ok(0);
            }
            let timeout_ns = u64::try_from(timeout_ms)
                .unwrap_or(0)
                .saturating_mul(1_000_000);
            let queue = platform.event_queue()?;
            let mut events = [EvqEvent::default(); 1];
            return match backend.evq_wait(queue, &mut events, timeout_ns) {
                Ok(_) => Ok(0),
                Err(error) => Err(error),
            };
        }
        if first_wait && ready == 0 && timeout_ms != 0 {
            for registration in &mut registrations {
                if !registration.tty_retry {
                    continue;
                }
                let handle = registration.reference.handle();
                let event = match TtyEvent::subscribe(backend, handle) {
                    Ok(event) => event,
                    Err(Errno::EINTR) => return Err(Errno::EINTR),
                    Err(_) => continue, // GET_READY-only provider or no spare handles.
                };
                registration.tty_event = Some(event);
                registration.tty_retry = false;
                registration.events = EV_SIGNALED;
                // Close the scan/subscribe race. From here on a change remains
                // pending even if it precedes EVQ_ADD.
                let bits = tty_readiness(backend, handle)?;
                ready = ready.saturating_add(apply_bits(registration, &entry_indices, fds, bits));
            }
            if ready != 0 {
                return Ok(ready);
            }
        }
        // Include all service calls, including the first subscription and
        // level recheck, in the caller's original deadline.
        let now = monotonic_ns(backend);
        if let Some(deadline) = deadline
            && now >= deadline
            && !first_wait
        {
            return Ok(0);
        }
        // Legacy terminals have no waitable source.
        if registrations
            .iter()
            .all(|registration| registration.tty_retry)
        {
            // Every source was already probed live, so a ready entry from the build pass is the
            // complete verdict; there is no kernel source left to collect.
            if pre_ready > 0 {
                return Ok(ready);
            }
            if timeout_ms == 0 {
                return Ok(0);
            }
            let sleep_ns = deadline.map_or(TTY_RETRY_NS, |deadline| {
                deadline.saturating_sub(now).clamp(1, TTY_RETRY_NS)
            });
            first_wait = false;
            backend.nanosleep(sleep_ns)?;
            continue;
        }
        let timeout_ns = match deadline {
            Some(deadline) => {
                let remaining = deadline.saturating_sub(now);
                if remaining == 0 {
                    if first_wait {
                        // A zero-timeout poll probes once; the kernel collects ready events
                        // before it sleeps, so a ready non-scheme source still reports.
                        1
                    } else {
                        return Ok(0);
                    }
                } else {
                    remaining
                }
            }
            None => 0,
        };
        // A build-pass verdict is already ready, so collect the remaining kernel sources
        // without sleeping (FreeBSD pollscan never waits once any descriptor is ready).
        let timeout_ns = if pre_ready > 0 {
            // EVQ_WAIT treats zero as an infinite wait, not a readiness scan.
            1
        } else {
            // A provider can die, or another poller on the same open file
            // can consume the hint. Bound the time until a fresh level scan.
            let limit = registrations
                .iter()
                .filter_map(|reg| {
                    if reg.tty_retry {
                        Some(TTY_RETRY_NS)
                    } else {
                        reg.tty_event.as_ref().map(|_| TTY_RECHECK_NS)
                    }
                })
                .min();
            match limit {
                Some(limit) if timeout_ns == 0 => limit,
                Some(limit) => timeout_ns.min(limit),
                None => timeout_ns,
            }
        };
        first_wait = false;
        let queue = platform.event_queue()?;
        let mut added = 0usize;
        for (position, registration) in registrations.iter().enumerate() {
            if registration.tty_retry {
                continue;
            }
            if let Err(error) = backend.evq_ctl(
                queue,
                EVQ_ADD,
                registration.source(),
                registration.events,
                u64::try_from(position).unwrap_or(0),
            ) {
                for (index, added_registration) in registrations.iter().enumerate() {
                    if added_registration.tty_retry || index >= position {
                        continue;
                    }
                    let _ = backend.evq_ctl(queue, EVQ_DEL, added_registration.source(), 0, 0);
                }
                return Err(error);
            }
            added = added.saturating_add(1);
        }
        let waited = if added == 0 {
            Ok(0)
        } else {
            // One record per registration is the whole scan bound. A level-triggered source is
            // re-queued by the kernel, so asking for MAX_POLL_FDS records makes a single ready
            // pipe repeat itself up to the array length instead of returning one verdict.
            let capacity = registrations.len().max(1);
            backend.evq_wait(queue, &mut events[..capacity], timeout_ns)
        };
        for registration in &registrations {
            if registration.tty_retry {
                continue;
            }
            let _ = backend.evq_ctl(queue, EVQ_DEL, registration.source(), 0, 0);
        }
        let count = match waited {
            Err(Errno::EBUSY) if attempt == 0 => {
                // A child inherited the parent's cached queue across fork; the queue allows
                // one waiter. Drop this process's handle and create its own queue, then retry.
                platform.reset_event_queue();
                attempt = 1;
                continue;
            }
            other => other?,
        };
        let mut fired = 0usize;
        for event in events.iter().take(count) {
            let Some(registration) = registrations.get(event.cookie as usize) else {
                continue;
            };
            if registration.tty_event.is_some() {
                let bits = tty_readiness(backend, registration.reference.handle())?;
                fired = fired.saturating_add(apply_bits(registration, &entry_indices, fds, bits));
                continue;
            }
            if registration.scheme
                && let Some(bits) = live_bits(backend, registration.reference.handle())
            {
                // Only the current live directions are a verdict; a delivered event is a
                // wake hint and may be stale.
                fired = fired.saturating_add(apply_bits(registration, &entry_indices, fds, bits));
                continue;
            }
            fired =
                fired.saturating_add(apply_mask(registration, &entry_indices, fds, event.events));
        }
        if pre_ready > 0 {
            // This pass was non-blocking; report every entry now carrying revents, including
            // the live and build-pass verdicts that were already counted.
            return Ok(fds.iter().filter(|entry| entry.revents != 0).count());
        }
        if fired > 0 {
            return Ok(fired);
        }
        if let Some(deadline) = deadline
            && monotonic_ns(backend) >= deadline
        {
            return Ok(0);
        }
    }
}

/// Re-probe interval for legacy terminals.
const TTY_RETRY_NS: u64 = 1_000_000;
const TTY_RECHECK_NS: u64 = 500_000_000;

/// Live readiness for a terminal endpoint (`GET_READY`).
fn tty_readiness<B: SysBackend>(backend: &B, handle: Handle) -> Result<i32, Errno> {
    let mut request = [0u8; raven_proto_tty::CALL_LEN];
    raven_proto_tty::encode_get_ready_request(&mut request);
    let mut response = [0u8; raven_proto_tty::CALL_LEN];
    let count = backend.call(handle, &request, &mut response)?;
    let bits =
        raven_proto_tty::decode_get_ready_response(response.get(..count).ok_or(Errno::EPROTO)?)
            .map_err(|_| Errno::EPROTO)?;
    let bits = i32::try_from(bits).map_err(|_| Errno::EPROTO)?;
    Ok(bits & (READY_READABLE | READY_WRITABLE | READY_HUP | READY_ERROR))
}

/// Translate the live `Call::Poll` bits into `revents` for every entry that named the source.
fn apply_bits<B: SysBackend, L: Lock>(
    registration: &Registration<'_, B, L>,
    entry_indices: &[usize],
    fds: &mut [Pollfd],
    bits: i32,
) -> usize {
    let mut fired = 0usize;
    for &index in registration.entries(entry_indices) {
        let Some(entry) = fds.get_mut(index) else {
            continue;
        };
        let requested = i32::from(entry.events);
        let mut revents = 0i16;
        if bits & READY_READABLE != 0 && requested & (POLLIN | POLLPRI) != 0 {
            revents |= POLLIN as i16;
        }
        if bits & READY_WRITABLE != 0 && requested & POLLOUT != 0 {
            revents |= POLLOUT as i16;
        }
        if bits & READY_HUP != 0 || registration.reference.is_eof() {
            revents |= POLLHUP as i16;
        }
        if bits & READY_ERROR != 0 {
            revents |= POLLERR as i16;
        }
        let revents = without_pollout_after_hup(revents);
        if revents != 0 {
            entry.revents = revents;
            fired = fired.saturating_add(1);
        }
    }
    fired
}

/// Translate a kernel event mask (socketpair/pipe/tty) into `revents`.
fn apply_mask<B: SysBackend, L: Lock>(
    registration: &Registration<'_, B, L>,
    entry_indices: &[usize],
    fds: &mut [Pollfd],
    mask: u32,
) -> usize {
    let mut fired = 0usize;
    for &index in registration.entries(entry_indices) {
        let Some(entry) = fds.get_mut(index) else {
            continue;
        };
        let requested = i32::from(entry.events);
        let revents = without_pollout_after_hup(delivered_revents(
            mask,
            requested,
            registration.reference.is_eof(),
        ));
        if revents != 0 {
            entry.revents = revents;
            fired = fired.saturating_add(1);
        }
    }
    fired
}

/// Non-consuming readiness query for a scheme socket (`Call::Poll`, K244).
fn live_bits<B: SysBackend>(backend: &B, handle: Handle) -> Option<i32> {
    let mut request = [0u8; 8];
    let used = SocketRequest::Call(Call::Poll).encode(&mut request).ok()?;
    let mut response = [0u8; 16];
    let count = backend
        .call(handle, request.get(..used)?, &mut response)
        .ok()?;
    match Response::decode(response.get(..count)?).ok()? {
        Response::Value(bits) => Some(bits),
        _ => None,
    }
}

/// The live level of `fd` for a scheme-backed socket, as `poll` obtains it.
///
/// `None` means the source has no attached notification event, so its level is the kernel
/// event queue's and not a server answer. The Linux-personality `epoll_wait` uses this same
/// query so a pending connection is reported exactly as `poll` reports it.
pub fn live_readiness<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
) -> Option<super::LiveReadiness> {
    let reference = platform.get(fd).ok()?;
    if !reference.poll_signaled() {
        return None;
    }
    let bits = live_bits(platform.backend(), reference.handle())?;
    Some(super::LiveReadiness {
        readable: bits & READY_READABLE != 0,
        writable: bits & READY_WRITABLE != 0,
        hup: bits & READY_HUP != 0,
    })
}

/// The attached notification event that wakes a wait for `fd`, if the source has one.
///
/// This is the wake hint, never the readiness verdict: the caller re-queries
/// [`live_readiness`] after the wait.
pub fn doorbell<B: SysBackend, L: Lock>(platform: &Platform<B, L>, fd: i32) -> Option<Handle> {
    let reference = platform.get(fd).ok()?;
    reference.poll_signaled().then(|| reference.poll_handle())
}

/// Monotonic nanoseconds, used for the remaining poll deadline.
pub fn monotonic_ns<B: SysBackend>(backend: &B) -> u64 {
    // The public CLOCK_MONOTONIC is 4; the kernel seam keeps its private 0/1 encoding.
    const KERNEL_CLOCK_MONOTONIC: u32 = 1;
    let Ok(time) = backend.clock_get(KERNEL_CLOCK_MONOTONIC) else {
        return 0;
    };
    let sec = u64::try_from(time.tv_sec).unwrap_or(0);
    let nsec = u64::try_from(time.tv_nsec).unwrap_or(0);
    sec.saturating_mul(1_000_000_000).saturating_add(nsec)
}

/// Wait until `fd` is readable. Used by a blocking socket read after netd reports `EAGAIN`.
pub fn wait_readable<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    timeout_ms: i32,
) -> Result<usize, Errno> {
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    poll(platform, &mut fds, timeout_ms)
}

/// Wait until `fd` is writable. Used to emulate a blocking write over the non-blocking kernel
/// pipe (`Platform::pipe2`) and duplex (`socketpair`) endpoints.
pub fn wait_writable<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    timeout_ms: i32,
) -> Result<usize, Errno> {
    let mut fds = [Pollfd {
        fd,
        events: POLLOUT as i16,
        revents: 0,
    }];
    poll(platform, &mut fds, timeout_ms)
}

/// POSIX and FreeBSD `pollscan` require `POLLOUT` never to accompany `POLLHUP`.
fn without_pollout_after_hup(revents: i16) -> i16 {
    if revents & (POLLHUP as i16) != 0 {
        revents & !(POLLOUT as i16)
    } else {
        revents
    }
}

/// Translate a kernel readiness mask into the caller's `poll` bits.
///
/// `eof` is the sticky tty-master hangup observed by `read`; it is the pty server's `POLLHUP`
/// until the scheme-file readiness path (PG-25) reports the level directly.
fn delivered_revents(mask: u32, requested: i32, eof: bool) -> i16 {
    let mut revents = 0i16;
    if mask & EV_SIGNALED != 0 {
        // The notification event is level-only: report the caller's requested bits.
        if requested & (POLLIN | POLLPRI) != 0 {
            revents |= POLLIN as i16;
        }
        if requested & POLLOUT != 0 {
            revents |= POLLOUT as i16;
        }
    }
    if mask & EV_READABLE != 0 && requested & (POLLIN | POLLPRI) != 0 {
        revents |= POLLIN as i16;
    }
    if mask & EV_WRITABLE != 0 && requested & POLLOUT != 0 {
        revents |= POLLOUT as i16;
    }
    if mask & EV_HUP != 0 || eof {
        revents |= POLLHUP as i16;
    }
    revents
}

/// `ppoll`.
///
/// The atomic signal-mask swap (`PG-26`) is not implemented; OpenSSH's packet path passes a
/// `NULL` mask. Poll with the caller's current mask and round the absolute timeout up to the
/// poll millisecond granularity. The mask is accepted but not swapped until PG-26 lands.
pub fn ppoll<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fds: &mut [Pollfd],
    timeout: Option<&raven_libc_abi::structs::Timespec>,
    _sigmask: Option<&[u64]>,
) -> Result<usize, Errno> {
    let timeout_ms = match timeout {
        None => -1,
        Some(value) => {
            if value.tv_sec < 0 || value.tv_nsec < 0 || value.tv_nsec >= 1_000_000_000 {
                return Err(Errno::EINVAL);
            }
            let nanos = i128::from(value.tv_sec)
                .saturating_mul(1_000_000_000)
                .saturating_add(i128::from(value.tv_nsec));
            let millis = nanos.saturating_add(999_999) / 1_000_000;
            i32::try_from(millis).unwrap_or(i32::MAX)
        }
    };
    poll(platform, fds, timeout_ms)
}
