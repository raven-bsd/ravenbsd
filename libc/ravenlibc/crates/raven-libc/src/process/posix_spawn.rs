// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `posix_spawn(3)`.
use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::{EINVAL, ENOENT, EOPNOTSUPP};
use raven_libc_abi::structs::{PosixSpawnFileActionsT, PosixSpawnattrT};
use raven_libc_proc::backend::ProcBackend;
use raven_libc_proc::consts::{P_PID, POSIX_SPAWN_RESETIDS, POSIX_SPAWN_SETPGROUP};
use raven_libc_proc::spawn_model::{SpawnAttr, SpawnCtx};

/// `POSIX_SPAWN_RESETIDS` is satisfied by the inherited child ids only when the caller is not
/// running with a different effective id. The kernel has no cross-process credential setter, so a
/// privileged caller fails closed before a child is created instead of claiming a reset it did
/// not make.
pub(crate) fn check_spawn_reset_ids(backend: &impl ProcBackend, attr: Option<&SpawnAttr>) -> c_int {
    let Some(attr) = attr else {
        return 0;
    };
    if attr.flags() & POSIX_SPAWN_RESETIDS == 0 {
        return 0;
    }
    if backend.geteuid() == backend.getuid() && backend.getegid() == backend.getgid() {
        0
    } else {
        EOPNOTSUPP
    }
}

/// Apply the valid spawn attributes that act on the child after creation.
///
/// `POSIX_SPAWN_SETPGROUP` targets the direct child through `PROC_SETPGID`; a zero group is the
/// child's own pid. The native boundary rejects a negative group before the child exists. If the
/// group join fails, the just-started child is terminated and reaped so the caller receives the
/// error with no live process and no pid.
pub(crate) fn apply_spawn_attributes(
    backend: &impl ProcBackend,
    child: c_int,
    attr: Option<&SpawnAttr>,
) -> c_int {
    let Some(attr) = attr else {
        return 0;
    };
    if attr.flags() & POSIX_SPAWN_SETPGROUP == 0 {
        return 0;
    }
    let Err(error) = backend.setpgid(child, attr.pgroup()) else {
        return 0;
    };
    let _ = raven_libc_sys::signal::proc_signal(child, raven_libc_abi::generated::signal::SIGKILL);
    let _ = backend.wait(P_PID, i64::from(child), 0);
    error
}

/// Spawn `path` with the caller's attributes, file actions and arrays.
///
/// # Safety
/// Every pointer follows its C contract; the two string arrays are NULL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawn(
    pid: *mut c_int,
    path: *const c_char,
    actions: *const PosixSpawnFileActionsT,
    attr: *const PosixSpawnattrT,
    argv: *const *const c_char,
    envp: *const *const c_char,
) -> c_int {
    if pid.is_null() {
        return EINVAL;
    }
    if path.is_null() {
        return ENOENT;
    }
    // SAFETY: the caller's two string arrays and path.
    let (program, arguments, environment) = unsafe {
        (
            crate::ffi::cstr::slice(path),
            crate::ffi::argv::collect(argv),
            crate::ffi::argv::collect(envp),
        )
    };
    let (arguments, environment) = match (arguments, environment) {
        (Ok(arguments), Ok(environment)) => (arguments, environment),
        (Err(error), _) | (_, Err(error)) => return i32::from(error.0),
    };
    let action_view = if actions.is_null() {
        None
    } else {
        // SAFETY: the caller's initialised file-action blob.
        Some(unsafe { crate::ffi::map_proc::actions_view(actions.cast_mut()) })
    };
    let action_list = action_view.as_ref().and_then(|view| view.get());
    let model = if attr.is_null() {
        None
    } else {
        // SAFETY: the caller's initialised attribute blob.
        Some(crate::ffi::map_proc::attr_model(unsafe {
            crate::ffi::map_proc::attr_view(attr.cast_mut())
        }))
    };
    let cwd = crate::ffi::platform::global().cwd();
    let table = match crate::process::parent_fd_table() {
        Ok(table) => table,
        Err(error) => return error,
    };
    let (sigmask, ignored) = crate::process::parent_signal_state();
    let ctx = SpawnCtx {
        table: &table,
        cwd: &cwd,
        sigmask,
        ignored,
        umask: crate::ffi::platform::global().umask(),
    };
    let mut env = crate::process::spawn_env::ParentSpawnEnv::new(&table);
    let backend = crate::ffi::procbackend::backend();
    let reset = check_spawn_reset_ids(&backend, model.as_ref());
    if reset != 0 {
        return reset;
    }
    match crate::ffi::map_proc::spawn(
        &backend,
        &mut env,
        &ctx,
        program,
        false,
        None,
        action_list,
        model.as_ref(),
        &arguments,
        &environment,
    ) {
        Ok(child) => {
            let attribute_error = apply_spawn_attributes(&backend, child, model.as_ref());
            if attribute_error != 0 {
                return attribute_error;
            }
            // SAFETY: the caller's non-NULL pid slot.
            unsafe { pid.write(child) };
            0
        }
        Err(error) => error,
    }
}
