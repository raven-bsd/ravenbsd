// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `system(3)`: the C41/C53 spawn-first protocol (A-stdlib-11) over the shell's process backend.
//!
//! `None` returns 1 without touching anything. The signal steps of the protocol are inert
//! because the C58 signal crate is not on this branch (there is no handler to block, ignore or
//! restore); the spawn and wait halves are real. Until `procd` exists the backend reports
//! `ENOSYS`, which the function returns as `-1` with `errno = ENOSYS` (RD-20).

use alloc::vec::Vec;

use raven_libc_abi::errno::Errno;
use raven_libc_proc::backend::ProcBackend;
use raven_libc_proc::consts::P_PID;
use raven_libc_proc::spawn_model::{FdEntry, SpawnCtx};
use raven_libc_signal::SigSet;
use raven_libc_signal::sigaction_abi::KernelSigAction;
use raven_libc_stdlib::proc::{Sig, SystemBackend};

/// The process state the shell adapter reads and changes around a `system` call.
pub(crate) trait SystemProcess {
    /// The caller's inherited descriptor snapshot.
    fn fd_table(&mut self) -> Result<Vec<FdEntry>, Errno>;
    /// The caller's working directory.
    fn cwd(&mut self) -> Vec<u8>;
    /// The caller's umask.
    fn umask(&self) -> u32;
    /// The caller's environment.
    fn envp(&mut self) -> Result<Vec<Vec<u8>>, Errno>;
    /// The caller's live blocked set and ignored-signal set.
    fn signal_state(&mut self) -> ([u8; 128], [u8; 128]);
    /// Change the caller's signal mask; returns the previous set.
    fn sigprocmask(&mut self, how: i32, set: &SigSet) -> Result<SigSet, Errno>;
    /// Query or install one signal disposition; returns the previous action.
    fn sigaction(
        &mut self,
        signo: i32,
        action: Option<&KernelSigAction>,
    ) -> Result<KernelSigAction, Errno>;
}

/// The `SpawnEnv` of a `system` spawn, which passes no file actions.
struct NoopEnv;

impl raven_libc_proc::spawn_model::SpawnEnv for NoopEnv {
    fn open(
        &mut self,
        _path: &[u8],
        _oflag: i32,
        _mode: u32,
    ) -> Result<u32, raven_libc_proc::errors::Errno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn is_dir(&mut self, _handle: u32) -> Result<bool, raven_libc_proc::errors::Errno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn close_temp(&mut self, _handle: u32) {}

    fn fd_path(&mut self, _handle: u32) -> Option<Vec<u8>> {
        None
    }
}

/// The signal set named by the protocol steps.
fn signal_set(signals: &[Sig]) -> SigSet {
    use raven_libc_abi::generated::signal::{SIGCHLD, SIGINT, SIGQUIT};

    let mut set = SigSet::empty();
    for signal in signals {
        let number = match signal {
            Sig::Chld => SIGCHLD,
            Sig::Int => SIGINT,
            Sig::Quit => SIGQUIT,
        };
        let _ = set.add(number);
    }
    set
}

/// Copy a signal set into the 128-byte `sigset_t` byte form the spawn request carries.
fn sigset_bytes(set: &SigSet) -> [u8; 128] {
    let mut bytes = [0u8; 128];
    for (word, chunk) in set.0.iter().zip(bytes.chunks_exact_mut(8)) {
        chunk.copy_from_slice(&word.to_le_bytes());
    }
    bytes
}

struct ShellSystem<'a, B: ProcBackend, P: SystemProcess> {
    backend: &'a B,
    process: &'a mut P,
    error: Option<Errno>,
}

impl<'a, B: ProcBackend, P: SystemProcess> ShellSystem<'a, B, P> {
    fn new(backend: &'a B, process: &'a mut P) -> Self {
        Self {
            backend,
            process,
            error: None,
        }
    }
}

impl<B: ProcBackend, P: SystemProcess> SystemBackend for ShellSystem<'_, B, P> {
    fn block(&mut self, _signals: &[Sig]) {}

    fn spawn_sh(&mut self, command: &[u8]) -> Result<i32, Errno> {
        let cwd = self.process.cwd();
        let ctx = SpawnCtx {
            table: &[],
            cwd: &cwd,
            sigmask: [0; 128],
            ignored: [0; 128],
            umask: self.process.umask(),
        };
        let argv = alloc::vec![b"sh".to_vec(), b"-c".to_vec(), command.to_vec()];
        let envp = match self.process.envp() {
            Ok(envp) => envp,
            Err(error) => {
                self.error = Some(error);
                return Err(error);
            }
        };
        let mut env = NoopEnv;
        let result = crate::ffi::map_proc::spawn(
            self.backend,
            &mut env,
            &ctx,
            b"/bin/sh",
            false,
            None,
            None,
            None,
            &argv,
            &envp,
        )
        .map_err(crate::ffi::map_proc::error);
        if let Err(error) = result {
            self.error = Some(error);
        }
        result
    }

    fn ignore(&mut self, _signals: &[Sig]) {}

    fn unblock_and_restore(&mut self) {}

    fn wait(&mut self, pid: i32) -> Result<i32, Errno> {
        self.backend
            .wait(P_PID, i64::from(pid), 0)
            .map(|result| result.status)
            .map_err(crate::ffi::map_proc::error)
    }
}

/// The live process state of the shell.
#[cfg(target_os = "none")]
struct RealProcess;

#[cfg(target_os = "none")]
impl SystemProcess for RealProcess {
    fn fd_table(&mut self) -> Result<Vec<FdEntry>, Errno> {
        crate::process::parent_fd_table().map_err(crate::ffi::map_proc::error)
    }

    fn cwd(&mut self) -> Vec<u8> {
        crate::ffi::platform::global().cwd()
    }

    fn umask(&self) -> u32 {
        crate::ffi::platform::global().umask()
    }

    fn envp(&mut self) -> Result<Vec<Vec<u8>>, Errno> {
        crate::process::exec_common::current_envp()
    }

    fn signal_state(&mut self) -> ([u8; 128], [u8; 128]) {
        crate::process::parent_signal_state()
    }

    fn sigprocmask(&mut self, how: i32, set: &SigSet) -> Result<SigSet, Errno> {
        let mut old = SigSet::empty();
        raven_libc_signal::maskops::sigprocmask(
            &raven_libc_signal::SysKernel,
            how,
            Some(set),
            Some(&mut old),
        )?;
        Ok(old)
    }

    fn sigaction(
        &mut self,
        signo: i32,
        action: Option<&KernelSigAction>,
    ) -> Result<KernelSigAction, Errno> {
        let mut previous = KernelSigAction::default();
        let new = action.map_or(0, |action| action as *const KernelSigAction as usize);
        // SAFETY: `previous` is a live 40-byte kernel action; `new` is either the caller's live
        // action or zero for a query, and the kernel copies in/out for the length of the call.
        let raw = unsafe {
            raven_libc_sys::arch::syscall3(
                raven_abi::syscall::SIGACTION,
                signo as usize,
                new,
                &mut previous as *mut KernelSigAction as usize,
            )
        };
        if raw < 0 {
            return Err(Errno(raw.unsigned_abs() as u16));
        }
        if let Some(action) = action {
            let disposition = raven_libc_signal::Disposition {
                handler: action.handler,
                mask: action.mask.first().copied().unwrap_or(0),
                flags: action.flags,
            };
            raven_libc_signal::action::sigaction(
                &crate::signal::DISP,
                signo,
                Some(&disposition),
                None,
            )
            .ok();
        }
        Ok(previous)
    }
}

/// Run `command` through `/bin/sh -c`; NULL returns 1 (a shell is available).
///
/// # Safety
/// `command` is NULL or a NUL-terminated string.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn system(command: *const core::ffi::c_char) -> core::ffi::c_int {
    if command.is_null() {
        return 1;
    }
    // SAFETY: the caller's NUL-terminated command line.
    let command = unsafe { crate::ffi::cstr::slice(command) };
    let backend = crate::ffi::procbackend::backend();
    let mut process = RealProcess;
    let mut shell = ShellSystem::new(&backend, &mut process);
    let status = raven_libc_stdlib::proc::system(&mut shell, Some(command));
    if status == -1 {
        let error = shell
            .error
            .unwrap_or(Errno(raven_libc_abi::errno::ENOSYS as u16));
        crate::ffi::errno::set(error);
    }
    status
}

#[cfg(test)]
#[path = "system_ut.rs"]
mod tests;
