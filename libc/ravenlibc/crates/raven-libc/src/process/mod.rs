// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The process family of the C-ABI shell (C64 4.6): `fork`, the `exec` forms, `posix_spawn`,
//! the wait family, identity, resource limits, `daemon`, `system` and the program-name data.
//!
//! Every export is a pointer check plus one call into `raven-libc-proc` through
//! [`crate::ffi::map_proc`]; the backend is [`crate::ffi::procbackend`]. `fork`, `execve` and
//! `posix_spawn` report the backend's `ENOSYS` until `procd` exists (H-18, PG-44/45/46); the
//! wait and identity calls keep the crate's local answers.

#[allow(non_snake_case)]
pub(crate) mod _Fork;
pub(crate) mod __progname;
pub(crate) mod __progname_full;
pub(crate) mod __raven_va_execl;
pub(crate) mod __raven_va_execle;
pub(crate) mod __raven_va_execlp;
pub(crate) mod daemon;
pub(crate) mod daemon_ops;
pub(crate) mod exec_common;
pub(crate) mod execl;
pub(crate) mod execle;
pub(crate) mod execlp;
pub(crate) mod exect;
pub(crate) mod execv;
pub(crate) mod execvP;
pub(crate) mod execve;
pub(crate) mod execvp;
pub(crate) mod execvpe;
pub(crate) mod fexecve;
pub(crate) mod fork;
pub(crate) mod getegid;
pub(crate) mod geteuid;
pub(crate) mod getgid;
pub(crate) mod getgroups;
pub(crate) mod getlogin;
pub(crate) mod getlogin_r;
pub(crate) mod getpgid;
pub(crate) mod getpgrp;
pub(crate) mod getpid;
pub(crate) mod getppid;
pub(crate) mod getpriority;
pub(crate) mod getprogname;
pub(crate) mod getrlimit;
pub(crate) mod getrusage;
pub(crate) mod getsid;
pub(crate) mod getuid;
pub(crate) mod initgroups;
pub(crate) mod issetugid;
pub(crate) mod nice;
pub(crate) mod posix_spawn;
pub(crate) mod posix_spawn_file_actions_addchdir;
pub(crate) mod posix_spawn_file_actions_addchdir_np;
pub(crate) mod posix_spawn_file_actions_addclose;
pub(crate) mod posix_spawn_file_actions_addclosefrom_np;
pub(crate) mod posix_spawn_file_actions_adddup2;
pub(crate) mod posix_spawn_file_actions_addfchdir_np;
pub(crate) mod posix_spawn_file_actions_addopen;
pub(crate) mod posix_spawn_file_actions_destroy;
pub(crate) mod posix_spawn_file_actions_init;
pub(crate) mod posix_spawnattr_destroy;
pub(crate) mod posix_spawnattr_getflags;
pub(crate) mod posix_spawnattr_getpgroup;
pub(crate) mod posix_spawnattr_getschedparam;
pub(crate) mod posix_spawnattr_getschedpolicy;
pub(crate) mod posix_spawnattr_getsigdefault;
pub(crate) mod posix_spawnattr_getsigmask;
pub(crate) mod posix_spawnattr_init;
pub(crate) mod posix_spawnattr_setflags;
pub(crate) mod posix_spawnattr_setpgroup;
pub(crate) mod posix_spawnattr_setschedparam;
pub(crate) mod posix_spawnattr_setschedpolicy;
pub(crate) mod posix_spawnattr_setsigdefault;
pub(crate) mod posix_spawnattr_setsigmask;
pub(crate) mod posix_spawnp;
pub(crate) mod prlimit;
pub(crate) mod program_invocation_name;
pub(crate) mod program_invocation_short_name;
pub(crate) mod setegid;
pub(crate) mod seteuid;
pub(crate) mod setgid;
pub(crate) mod setgroups;
pub(crate) mod setlogin;
pub(crate) mod setpgid;
pub(crate) mod setpgrp;
pub(crate) mod setpriority;
pub(crate) mod setprogname;
pub(crate) mod setregid;
pub(crate) mod setreuid;
pub(crate) mod setrlimit;
pub(crate) mod setsid;
pub(crate) mod setuid;
pub(crate) mod spawn_env;
pub(crate) mod times;
pub(crate) mod va_args;
pub(crate) mod vfork;
pub(crate) mod wait;
pub(crate) mod wait3;
pub(crate) mod wait4;
pub(crate) mod wait6;
pub(crate) mod waitid;
pub(crate) mod waitpid;

/// Snapshot the open descriptors for the `posix_spawn` file-action applier.
///
/// The spawn model resolves actions such as `adddup2` against the parent's fd table. The
/// snapshot is the fd layer's live inheritance view, not a fixed-slot probe; each descriptor's
/// OFD identity is read so the child inherits the real kind, status bits and notification event.
pub(crate) fn parent_fd_table()
-> Result<alloc::vec::Vec<raven_libc_proc::spawn_model::FdEntry>, raven_libc_proc::errors::Errno> {
    use raven_abi::types::Handle;
    use raven_libc_platform::SysBackend as _;
    use raven_libc_platform::fd::inherit::{ENV_NAME, FdMap, kind_byte};

    let platform = crate::ffi::platform::global();
    let Some(encoded) = platform.exec_fdmap_env().map_err(platform_errno)? else {
        return Ok(alloc::vec::Vec::new());
    };
    let value = encoded
        .strip_prefix(ENV_NAME)
        .and_then(|rest| rest.strip_prefix(b"="))
        .ok_or(raven_libc_proc::errors::EINVAL)?;
    let block = FdMap::decode_env(value).map_err(platform_errno)?;
    let mut table = alloc::vec::Vec::with_capacity(block.entries.len());
    for entry in block.entries {
        let ofd = platform.get(entry.fd).map_err(platform_errno)?;
        let event = if ofd.poll_signaled() {
            ofd.poll_handle().0
        } else {
            0
        };
        // The exec view duplicates the notification event so the new image keeps its doorbell;
        // the spawn transfer pins the live handle itself, so release that duplicate.
        if entry.event != 0 && entry.event != event {
            let _ = platform.backend().handle_close(Handle(entry.event));
        }
        table.push(raven_libc_proc::spawn_model::FdEntry {
            fd: entry.fd,
            handle: ofd.handle().0,
            kind: kind_byte(ofd.kind()),
            status: ofd.status(),
            event,
            cloexec: platform.cloexec(entry.fd).map_err(platform_errno)?,
        });
    }
    Ok(table)
}

/// Convert the platform's native errno into the C errno value the model uses.
fn platform_errno(error: raven_libc_platform::Errno) -> raven_libc_proc::errors::Errno {
    i32::from(error.0)
}

/// The parent's inherited signal state for a spawn request.
///
/// Returns the live blocked set and the signals the process currently ignores. A child starts
/// with no mask and default dispositions, so an empty snapshot would claim an inheritance the
/// child does not receive.
pub(crate) fn parent_signal_state() -> ([u8; 128], [u8; 128]) {
    let mut sigmask = [0u8; 128];
    let word = raven_libc_signal::current_mask(&raven_libc_signal::SysKernel);
    word_to_sigset(word, &mut sigmask);

    let mut ignored = [0u8; 128];
    for signo in 1..=64i32 {
        if crate::signal::DISP.read(signo).handler == 1 {
            set_signal_bit(&mut ignored, signo);
        }
    }
    (sigmask, ignored)
}

/// Copy the libc mask word into the 128-byte `sigset_t` form.
///
/// Bit `n - 1` is signal `n`; the byte order is the little-endian `sigset_t` the spawn request
/// and the auxiliary-vector page carry.
fn word_to_sigset(word: u64, set: &mut [u8; 128]) {
    let mut bit = 0usize;
    while bit < 64 {
        let mask = 1u64
            .checked_shl(u32::try_from(bit).unwrap_or(0))
            .unwrap_or(0);
        if word & mask != 0
            && let Some(signo) = i32::try_from(bit)
                .ok()
                .and_then(|value| value.checked_add(1))
        {
            set_signal_bit(set, signo);
        }
        bit = bit.saturating_add(1);
    }
}

fn set_signal_bit(set: &mut [u8; 128], signo: i32) {
    if !(1..=64).contains(&signo) {
        return;
    }
    let bit = usize::try_from(signo).unwrap_or(1).saturating_sub(1);
    let slot = bit >> 3;
    let shift = u32::try_from(bit & 7).unwrap_or(0);
    if let Some(byte) = set.get_mut(slot) {
        *byte |= 1u8.checked_shl(shift).unwrap_or(0);
    }
}

#[cfg(test)]
#[path = "mod_ut.rs"]
mod tests;
