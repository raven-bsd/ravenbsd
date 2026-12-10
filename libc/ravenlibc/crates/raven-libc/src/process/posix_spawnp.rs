// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `posix_spawnp(3)`.
use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::{EINVAL, ENOENT};
use raven_libc_abi::structs::{PosixSpawnFileActionsT, PosixSpawnattrT};
use raven_libc_proc::spawn_model::SpawnCtx;

use super::posix_spawn::{apply_spawn_attributes, check_spawn_reset_ids};

/// Spawn `file`, searching `PATH`, with the caller's attributes and arrays.
///
/// # Safety
/// Every pointer follows its C contract; the two string arrays are NULL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawnp(
    pid: *mut c_int,
    file: *const c_char,
    actions: *const PosixSpawnFileActionsT,
    attr: *const PosixSpawnattrT,
    argv: *const *const c_char,
    envp: *const *const c_char,
) -> c_int {
    if pid.is_null() {
        return EINVAL;
    }
    if file.is_null() {
        return ENOENT;
    }
    // SAFETY: the caller's two string arrays and file name.
    let (program, arguments, environment) = unsafe {
        (
            crate::ffi::cstr::slice(file),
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
        true,
        crate::process::exec_common::path_env(),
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
