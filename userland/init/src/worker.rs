// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! One supervision worker per running service.
//!
//! A worker owns the whole lifecycle of one service: spawn, readiness polling, `PROC_WAIT`,
//! restart delay and the next spawn. The supervisor state machine decides every transition; the
//! worker only performs the syscalls and reports events with the generation it was given, so a
//! late wait or a cancelled restart cannot resurrect a stopped service.

use alloc::string::ToString;
use alloc::sync::Arc;
#[cfg(feature = "restart-fixture")]
use core::sync::atomic::{AtomicU64, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_proto_svc::State;
use raven_rt::event::{EventQueue, EvqEvent, SIGNALED};
use raven_rt::spawn::RtSys;
use raven_rt::sync::Mutex;
use raven_svc_manifest::{Manifest, Readiness};

use crate::boot::{self, Core};

/// Scheme-readiness poll interval.
const READINESS_POLL_MS: u64 = 10;
/// A poll gap above this is a stall of the worker itself, not service slowness.
const READINESS_STALL_MS: u64 = 500;
/// Status published for a genuine wait error. A child exit is 0..=255, so this cannot be
/// confused with a real exit or a signal-derived 128+signal status.
pub const WAIT_ERROR_CODE: i32 = -1;

/// Wait for `handle` and return the child's real exit status.
///
/// `THREAD_KICK` may interrupt `PROC_WAIT` with `EINTR`; that is not an exit and must be
/// retried. A genuine wait error is returned so the caller can publish [`WAIT_ERROR_CODE`]
/// instead of inventing a child exit.
pub fn wait_child_status(handle: Handle) -> Result<i32, Errno> {
    let mut sys = RtSys;
    loop {
        let mut code = 0i32;
        match sys.proc_wait(handle, &mut code) {
            Ok(()) => return Ok(code),
            Err(Errno::EINTR) => continue,
            Err(error) => return Err(error),
        }
    }
}

#[cfg(feature = "restart-fixture")]
static RST_READY: AtomicU64 = AtomicU64::new(0);

/// Watch the actual child handle during readiness only. Exit is level
/// triggered, including when it precedes registration or orphan reaping.
/// Only PROC_WAIT collects the status.
struct ExitWatch(EventQueue);

impl ExitWatch {
    fn new(handle: Handle) -> Result<Self, Errno> {
        let watch = Self(EventQueue::create()?);
        watch.0.add(handle, SIGNALED, 1)?;
        Ok(watch)
    }

    fn exited(&self, timeout_ns: u64) -> Result<bool, Errno> {
        // Zero waits forever. Use the shortest finite timeout for a level scan.
        match self.0.wait(&mut [EvqEvent::default()], timeout_ns) {
            Ok(count) => Ok(count != 0),
            Err(Errno::EINTR) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

impl Drop for ExitWatch {
    fn drop(&mut self) {
        let _ = raven_rt::handle_close(self.0.handle());
    }
}

enum ReadinessOutcome {
    Ready,
    Exited,
    Failed,
}

/// Worker thread entry point. The argument packs the index and generation.
pub fn thread(argument: usize) {
    run(argument);
}

fn run(argument: usize) {
    let index = argument & 0xFFFF_FFFF;
    let mut generation = (argument >> 32) as u64;
    let Some(core) = boot::core_handle() else {
        return;
    };
    loop {
        let Some(manifest) = ready_manifest(&core, index, generation) else {
            return;
        };
        let from_root = boot::service_root_exec(&core, index);
        let handle = match boot::spawn_service(&manifest, from_root) {
            Ok(handle) => handle,
            Err(reason) => {
                let notices = {
                    let mut guard = core.lock();
                    guard.supervisor.spawn_failed(index, generation, reason)
                };
                boot::emit(&core, &notices);
                return;
            }
        };
        let notices = {
            let mut guard = core.lock();
            guard
                .supervisor
                .spawned(index, generation, handle, boot::now_ms())
        };
        boot::emit(&core, &notices);
        if core.lock().supervisor.stop_pending(index, generation) {
            let _ = raven_rt::proc_terminate(handle, 0);
        }

        let (code, readiness_failed) = match manifest.readiness {
            Readiness::Scheme | Readiness::File => {
                let result = ExitWatch::new(handle).and_then(|watch| {
                    if manifest.readiness == Readiness::Scheme {
                        wait_for_scheme(&core, index, generation, &manifest, &watch)
                    } else {
                        wait_for_log(&core, index, generation, &manifest, &watch)
                    }
                });
                if let Err(error) = result {
                    raven_rt::console_eprintln!("svcd: {} exit watch: {error:?}", manifest.name);
                }
                let failed = matches!(result, Err(_) | Ok(ReadinessOutcome::Failed));
                if failed {
                    let _ = raven_rt::proc_terminate(handle, i32::from(result.is_err()));
                }
                (wait_child_status(handle).unwrap_or(WAIT_ERROR_CODE), failed)
            }
            _ => (wait_child_status(handle).unwrap_or(WAIT_ERROR_CODE), false),
        };

        let now = boot::now_ms();
        let (outcome, exit_when_exits) = {
            let mut guard = core.lock();
            let outcome = guard.supervisor.exited(index, generation, code, now);
            let name = guard
                .supervisor
                .services()
                .get(index)
                .map(|service| service.name.as_str());
            let exit_when = !readiness_failed
                && name.is_some_and(|name| guard.config.exit_when_exits.as_deref() == Some(name));
            (outcome, exit_when)
        };
        // Shutdown must see the wait result before this handle becomes invalid.
        let _ = raven_rt::handle_close(handle);
        boot::emit(&core, &outcome.notices);
        if exit_when_exits {
            core.lock().exit_code = Some(code);
            boot::wake_supervisor();
        }
        if let Some(request) = outcome.start {
            boot::spawn_worker(&core, request.index, request.generation);
            // Only the isolated restart fixture delays retirement. Leave
            // its first restart untouched for the quiet-switch control.
            #[cfg(feature = "restart-fixture")]
            if manifest.exec == "/usr/libexec/srrestart" && manifest.name == "rst" && generation > 1 {
                while RST_READY.load(Ordering::Acquire) < request.generation {
                    let _ = raven_rt::nanosleep(10_000_000);
                }
                let _ = raven_rt::nanosleep(100_000_000);
            }
            return;
        }
        match outcome.restart {
            Some(restart) => {
                if restart.delay_ms > 0 {
                    let _ = raven_rt::nanosleep(u64::from(restart.delay_ms) * 1_000_000);
                }
                let now = boot::now_ms();
                let current = {
                    let mut guard = core.lock();
                    guard
                        .supervisor
                        .begin_restart(index, restart.generation, now)
                };
                if !current {
                    return;
                }
                generation = restart.generation;
            }
            None => return,
        }
    }
}

fn ready_manifest(core: &Arc<Mutex<Core>>, index: usize, generation: u64) -> Option<Manifest> {
    let mut guard = core.lock();
    if !guard.supervisor.claim_spawn(index, generation) {
        return None;
    }
    guard.supervisor.services().get(index).cloned()
}

/// Check the first advertised scheme until registration, child exit or timeout.
fn wait_for_scheme(
    core: &Arc<Mutex<Core>>,
    index: usize,
    generation: u64,
    manifest: &Manifest,
    watch: &ExitWatch,
) -> Result<ReadinessOutcome, Errno> {
    let Some(scheme) = manifest
        .provides
        .iter()
        .find_map(|provide| provide.strip_prefix("scheme:"))
    else {
        let notices = {
            let mut guard = core.lock();
            guard.supervisor.spawn_failed(
                index,
                generation,
                "readiness is scheme but no scheme is provided".to_string(),
            )
        };
        boot::emit(core, &notices);
        return Ok(ReadinessOutcome::Failed);
    };
    let path = alloc::format!("{scheme}:");
    let client = raven_scheme::Client::new();
    // First poll timestamp for the diagnostic line; readiness rules are unchanged.
    let polled_at = boot::now_ms();
    let spawned_at = {
        let mut guard = core.lock();
        let spawned_at = guard
            .supervisor
            .runtime()
            .get(index)
            .and_then(|runtime| runtime.ready_timing.spawned_ms);
        guard.supervisor.polled(index, generation, polled_at);
        spawned_at
    };
    // Start the stall accounting at the spawn, so time spent setting up the watch is credited
    // too instead of being charged silently before the first poll.
    let mut last_poll = spawned_at.unwrap_or(polled_at);
    loop {
        if let Ok(handle) = client.open(&path, 1) {
            let _ = client.close(handle);
            if watch.exited(1)? {
                return Ok(ReadinessOutcome::Exited);
            }
            let notices = {
                let mut guard = core.lock();
                guard.supervisor.ready(index, generation, boot::now_ms())
            };
            boot::emit(core, &notices);
            #[cfg(feature = "restart-fixture")]
            if manifest.exec == "/usr/libexec/srrestart" && manifest.name == "rst" {
                RST_READY.store(generation, Ordering::Release);
            }
            return Ok(if notices.is_empty() {
                ReadinessOutcome::Failed
            } else {
                ReadinessOutcome::Ready
            });
        }
        let now = boot::now_ms();
        let gap = now.saturating_sub(last_poll);
        last_poll = now;
        // Only observed time counts: credit a gap in which this worker did not run, such as a
        // TCG guest descheduled by the host, back to the readiness window. A hung child leaves
        // the worker polling on time, so the deadline still fires.
        let stalled = gap.saturating_sub(READINESS_STALL_MS);
        let timed_out = {
            let mut guard = core.lock();
            if stalled > 0 {
                guard
                    .supervisor
                    .extend_readiness(index, generation, stalled);
            }
            guard.supervisor.readiness_timed_out(index, generation, now)
        };
        if !timed_out.is_empty() {
            boot::emit(core, &timed_out);
            return Ok(ReadinessOutcome::Failed);
        }
        let alive = {
            let guard = core.lock();
            guard
                .supervisor
                .runtime()
                .get(index)
                .is_some_and(|runtime| {
                    runtime.generation == generation && runtime.state == State::Starting
                })
        };
        if !alive {
            return Ok(ReadinessOutcome::Failed);
        }
        if watch.exited(READINESS_POLL_MS * 1_000_000)? {
            return Ok(ReadinessOutcome::Exited);
        }
    }
}

/// Wait until `ready_file` contains `ready_match`, or the child exits/times out.
///
/// sshd logs `Server listening on ...` only after `listen()` has succeeded, so the line is a
/// real listener-ready signal. The file is read through the existing `file:` scheme; a missing or
/// partially written file is retried, never treated as a sleep.
fn wait_for_log(
    core: &Arc<Mutex<Core>>,
    index: usize,
    generation: u64,
    manifest: &Manifest,
    watch: &ExitWatch,
) -> Result<ReadinessOutcome, Errno> {
    let path = alloc::format!("file:{}", manifest.ready_file);
    let needle = manifest.ready_match.as_bytes();
    let client = raven_scheme::Client::new();
    let polled_at = boot::now_ms();
    let spawned_at = {
        let mut guard = core.lock();
        let spawned_at = guard
            .supervisor
            .runtime()
            .get(index)
            .and_then(|runtime| runtime.ready_timing.spawned_ms);
        guard.supervisor.polled(index, generation, polled_at);
        spawned_at
    };
    let mut last_poll = spawned_at.unwrap_or(polled_at);
    loop {
        if let Ok(handle) = client.open(&path, 1) {
            let mut data = alloc::vec::Vec::new();
            let mut offset = 0u64;
            loop {
                let mut chunk = [0u8; 1024];
                match client.read(handle, offset, &mut chunk) {
                    Ok(0) => break,
                    Ok(count) => {
                        data.extend_from_slice(&chunk[..count]);
                        offset = offset.saturating_add(u64::try_from(count).unwrap_or(0));
                        if data.windows(needle.len()).any(|window| window == needle) {
                            break;
                        }
                        if data.len() >= 64 * 1024 {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let found = data.windows(needle.len()).any(|window| window == needle);
            let _ = client.close(handle);
            if found {
                if watch.exited(1)? {
                    return Ok(ReadinessOutcome::Exited);
                }
                let notices = {
                    let mut guard = core.lock();
                    guard.supervisor.ready(index, generation, boot::now_ms())
                };
                boot::emit(core, &notices);
                return Ok(if notices.is_empty() {
                    ReadinessOutcome::Failed
                } else {
                    ReadinessOutcome::Ready
                });
            }
        }
        let now = boot::now_ms();
        let gap = now.saturating_sub(last_poll);
        last_poll = now;
        let stalled = gap.saturating_sub(READINESS_STALL_MS);
        let timed_out = {
            let mut guard = core.lock();
            if stalled > 0 {
                guard
                    .supervisor
                    .extend_readiness(index, generation, stalled);
            }
            guard.supervisor.readiness_timed_out(index, generation, now)
        };
        if !timed_out.is_empty() {
            boot::emit(core, &timed_out);
            return Ok(ReadinessOutcome::Failed);
        }
        let alive = {
            let guard = core.lock();
            guard
                .supervisor
                .runtime()
                .get(index)
                .is_some_and(|runtime| {
                    runtime.generation == generation && runtime.state == State::Starting
                })
        };
        if !alive {
            return Ok(ReadinessOutcome::Failed);
        }
        if watch.exited(READINESS_POLL_MS * 1_000_000)? {
            return Ok(ReadinessOutcome::Exited);
        }
    }
}
