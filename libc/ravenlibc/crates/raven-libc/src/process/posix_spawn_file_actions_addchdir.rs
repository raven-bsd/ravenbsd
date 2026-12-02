// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `posix_spawn_file_actions_addchdir`: the FreeBSD alias of
//! `posix_spawn_file_actions_addchdir_np(3)`.
//!
//! `freebsd:lib/libc/gen/posix_spawn.c` @ 133344405f532bd54ff3629a77d4c4e062f01fdb
//! declares it with `__weak_reference(posix_spawn_file_actions_addchdir_np,
//! posix_spawn_file_actions_addchdir)`. The implementation and its file-actions
//! semantics are in the `_np` module; this is a one-symbol archive member.

use core::ffi::{c_char, c_int};

use raven_libc_abi::structs::PosixSpawnFileActionsT;

/// Append a `CHDIR` action (the BSD spelling).
///
/// # Safety
/// The blob and the path follow their C contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawn_file_actions_addchdir(
    actions: *mut PosixSpawnFileActionsT,
    path: *const c_char,
) -> c_int {
    // SAFETY: the same contract as `_np`.
    unsafe {
        super::posix_spawn_file_actions_addchdir_np::posix_spawn_file_actions_addchdir_np(
            actions, path,
        )
    }
}
