// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Shutdown's durable ordering: quiesce consumers, sync with storage alive,
//! then request the root-only kernel power action. Any failure refuses reset.

#![cfg_attr(target_os = "none", no_std)]
#![allow(unsafe_code)]

use raven_abi::errno::Errno;

/// Requested platform power action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Reboot.
    Reboot,
    /// Halt; ACPI/PSCI platforms use soft-off so a virtual machine exits cleanly.
    Halt,
    /// Power off.
    PowerOff,
}

/// Phase whose failure prevented a normal shutdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Authenticate before changing any lifecycle state.
    Authorize,
    /// Stop consumers without removing filesystem/transport providers.
    Quiesce,
    /// Flush dirty state while the storage dependency chain remains alive.
    Sync,
    /// Invoke the actual kernel power action.
    Power,
}

/// An actual operation failure; never converted into permission to reboot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    /// Failing phase.
    pub phase: Phase,
    /// Original error.
    pub error: Errno,
}

/// Platform seam used by both the real commands and ordered failure controls.
pub trait Backend {
    /// Prepare a stable service graph and await real consumer exits.
    fn quiesce(&mut self) -> Result<(), Errno>;
    /// Flush all mounted filesystems and managed backing state.
    fn sync(&mut self) -> Result<(), Errno>;
    /// Request platform reset/power; the real syscall does not return on success.
    fn power(&mut self, kind: Kind) -> Result<(), Errno>;
}

/// Execute the same fail-closed sequence on host controls and on the target.
pub fn execute(backend: &mut impl Backend, euid: u32, kind: Kind) -> Result<(), Failure> {
    if euid != 0 {
        return Err(Failure {
            phase: Phase::Authorize,
            error: Errno::EPERM,
        });
    }
    backend.quiesce().map_err(|error| Failure {
        phase: Phase::Quiesce,
        error,
    })?;
    backend.sync().map_err(|error| Failure {
        phase: Phase::Sync,
        error,
    })?;
    backend.power(kind).map_err(|error| Failure {
        phase: Phase::Power,
        error,
    })
}

#[cfg(target_os = "none")]
mod program {
    use super::{Backend, Errno, Kind, execute};
    use core::sync::atomic::{AtomicU32, Ordering};
    use raven_abi::types::clock;
    use raven_proto_net::{IfaceRequest, IfaceResponse};
    use raven_proto_svc::{PREPARE_SHUTDOWN, ShutdownState};
    use raven_scheme::Client;

    const PROC_REBOOT: usize = 0x46;
    // Keep the existing five-second service-stop bound. Sync has its own
    // bounded thirty-second budget rather than an unbounded inline fallback.
    const QUIESCE_MS: u64 = 5_000;
    const NETWORK_QUIESCE_MS: u64 = 1_000;
    const SYNC_MS: u64 = 30_000;
    const SIGHUP: u32 = 1;
    const SIGTERM: u32 = 15;
    const SIG_IGN: usize = 1;
    static RESULT: AtomicU32 = AtomicU32::new(0);

    /// Once shutdown starts, survive the terminal hangup or service teardown
    /// caused by resetting the invoking SSH session before the power action.
    fn ignore_teardown_signals() -> Result<(), Errno> {
        let action = raven_abi::signal::SigAction {
            handler: SIG_IGN,
            ..Default::default()
        };
        raven_rt::sys::sigaction(SIGHUP, &action)?;
        raven_rt::sys::sigaction(SIGTERM, &action)?;
        Ok(())
    }

    /// Ask netd to reset live TCP sessions and drain its final frames.
    fn network_quiesce() -> Result<(), Errno> {
        let client = Client::new();
        let handle = client.open("net:", 1)?;
        let result = (|| {
            let mut request = [0u8; 16];
            let length = IfaceRequest::Quiesce
                .encode(&mut request)
                .map_err(|_| Errno::EIO)?;
            let mut response = [0u8; 64];
            let read = client.call(handle, &request[..length], &mut response)?;
            match IfaceResponse::decode(response.get(..read).ok_or(Errno::EPROTO)?)
                .map_err(|_| Errno::EPROTO)?
            {
                IfaceResponse::Ok | IfaceResponse::Count { .. } => Ok(()),
                IfaceResponse::Err(error) => Err(error),
                _ => Err(Errno::EPROTO),
            }
        })();
        let _ = client.close(handle);
        result
    }

    fn quiesce() -> Result<(), Errno> {
        let client = Client::new();
        let handle = client.open("svc:", 1)?;
        let result = (|| {
            loop {
                let mut response = [0; 1];
                let length = client.call(handle, &[PREPARE_SHUTDOWN], &mut response)?;
                match ShutdownState::decode(response.get(..length).ok_or(Errno::EPROTO)?)
                    .map_err(|_| Errno::EPROTO)?
                {
                    ShutdownState::Ready => return Ok(()),
                    ShutdownState::Pending => {
                        let _ = raven_rt::nanosleep(10_000_000);
                    }
                }
            }
        })();
        let _ = client.close(handle);
        result
    }

    fn phase_thread(phase: usize) {
        let result = match phase {
            0 => quiesce(),
            1 => raven_rt::fs::sync(),
            _ => network_quiesce(),
        };
        RESULT.store(
            result.err().map_or(0, |error| u32::from(error.0)),
            Ordering::Release,
        );
    }

    fn now_ms() -> Result<u64, Errno> {
        let now = raven_rt::clock_get(clock::MONOTONIC)?;
        let seconds = u64::try_from(now.tv_sec).map_err(|_| Errno::EIO)?;
        let nanos = u64::try_from(now.tv_nsec).map_err(|_| Errno::EIO)?;
        seconds
            .checked_mul(1000)
            .and_then(|ms| ms.checked_add(nanos / 1_000_000))
            .ok_or(Errno::EIO)
    }

    fn bounded_phase(phase: usize, budget_ms: u64) -> Result<(), Errno> {
        let started = now_ms()?;
        let deadline = started.checked_add(budget_ms).ok_or(Errno::EIO)?;
        RESULT.store(u32::from(Errno::EIO.0), Ordering::Release);
        let thread = raven_rt::thread::spawn(phase_thread, phase, 64 * 1024)?;
        while !thread.is_finished() {
            let now = now_ms()?;
            if now < started || now >= deadline {
                return Err(Errno::ETIMEDOUT);
            }
            match raven_rt::nanosleep(10_000_000) {
                Ok(()) | Err(Errno::EINTR) => {}
                Err(error) => return Err(error),
            }
        }
        thread.join()?;
        Errno::from_ret(-(RESULT.load(Ordering::Acquire) as isize)).map(|_| ())
    }

    struct Platform;
    impl Backend for Platform {
        fn quiesce(&mut self) -> Result<(), Errno> {
            raven_rt::console_println!("shutdown: resetting network sessions");
            // Best effort: a missing netd must not prevent an otherwise valid shutdown. The
            // bounded helper prevents a wedged network service from blocking the power path.
            let _ = bounded_phase(2, NETWORK_QUIESCE_MS);
            raven_rt::console_println!("shutdown: quiescing consumers; storage retained");
            bounded_phase(0, QUIESCE_MS)
        }
        fn sync(&mut self) -> Result<(), Errno> {
            raven_rt::console_println!("shutdown: syncing filesystems");
            bounded_phase(1, SYNC_MS)?;
            raven_rt::console_println!("shutdown: filesystems synced");
            Ok(())
        }
        fn power(&mut self, kind: Kind) -> Result<(), Errno> {
            let (name, flags) = match kind {
                Kind::Reboot => ("reboot", 0),
                Kind::Halt => ("halt", 0x0000_0008),
                Kind::PowerOff => ("poweroff", 0x0000_4000),
            };
            raven_rt::console_println!("shutdown: {name}");
            // SAFETY: scalar flags only; the kernel independently checks euid
            // and flags. Success never returns. No synthetic exit is accepted.
            let ret = unsafe { raven_rt::sys::syscall1(PROC_REBOOT, flags) };
            Errno::from_ret(ret)?;
            Err(Errno::EIO)
        }
    }

    fn run_kind(kind: Kind) -> i32 {
        let credentials = match raven_rt::proc::credentials() {
            Ok(credentials) => credentials,
            Err(error) => {
                raven_rt::eprintln!("shutdown: credentials: {}", error.description());
                return 1;
            }
        };
        if let Err(error) = ignore_teardown_signals() {
            raven_rt::eprintln!(
                "shutdown: signal setup: {}; refusing power action",
                error.description()
            );
            return 1;
        }
        match execute(&mut Platform, credentials.euid, kind) {
            Ok(()) => 1, // The real power action cannot return successfully.
            Err(failure) => {
                raven_rt::eprintln!(
                    "shutdown: {:?}: {}; refusing power action",
                    failure.phase,
                    failure.error.description()
                );
                1
            }
        }
    }

    /// Parse and execute `shutdown -r|-h|-p now`.
    pub fn run_shutdown(argv: &[&str]) -> i32 {
        let kind = match argv.get(1..).unwrap_or(&[]) {
            ["-r", "now"] => Kind::Reboot,
            ["-h", "now"] => Kind::Halt,
            ["-p", "now"] => Kind::PowerOff,
            _ => {
                raven_rt::eprintln!("usage: shutdown -r|-h|-p now");
                return 2;
            }
        };
        run_kind(kind)
    }
    /// Execute reboot through the shared durability barrier.
    pub fn run_reboot() -> i32 {
        run_kind(Kind::Reboot)
    }
    /// Execute poweroff through the shared durability barrier.
    pub fn run_poweroff() -> i32 {
        run_kind(Kind::PowerOff)
    }
}

#[cfg(target_os = "none")]
pub use program::{run_poweroff, run_reboot, run_shutdown};

#[cfg(not(target_os = "none"))]
pub use host::{run_poweroff, run_reboot, run_shutdown};

#[cfg(not(target_os = "none"))]
mod host {
    /// Host CLI stub; not a platform power-action implementation or qualification.
    pub fn run_shutdown(_argv: &[&str]) -> i32 {
        1
    }
    /// Host CLI stub.
    pub fn run_reboot() -> i32 {
        1
    }
    /// Host CLI stub.
    pub fn run_poweroff() -> i32 {
        1
    }
}

#[cfg(test)]
#[path = "shutdown_ut.rs"]
mod tests;
