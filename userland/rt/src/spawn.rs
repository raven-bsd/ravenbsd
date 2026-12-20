// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Create a child process from an ELF file in the initfs or on a file server.
//!
//! P9a moved the loader into the shared `raven-spawn` crate so `raven-rt` and ravenlibc use one
//! planning, mapping and stack-image implementation. This module keeps the runtime's public
//! `raven_rt::spawn` surface as a re-export.
//!
//! The re-export still includes the PG-49 `PT_INTERP` mapping and the PG-50 auxiliary vector
//! (`AT_BASE` for an `ET_DYN` interpreter, `AT_PHDR`/`AT_PHNUM` for the main image); the code
//! lives in `crates/raven-spawn/src/lib.rs`.

pub use raven_spawn::*;

#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
use raven_abi::types::Handle;

/// Plan the main ELF and optional interpreter from temporary read-only ranges.
/// The child maps its own segments from the same verified archive offsets.
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
pub fn spawn_verified_with<S: Sys>(
    initfs: &raven_initfs::Initfs<'_>,
    path: &str,
    options: &SpawnOptions<'_>,
    cwd: &[u8],
    fdmap: &[SpawnFd],
    sys: &mut S,
) -> Result<Handle, SpawnError> {
    let entry = initfs.find_metadata(path).ok_or(SpawnError::NotFound)?;
    crate::sys::with_initfs_entry(entry, |image| {
        let mut spawn = |interpreter: Option<(&[u8], u64)>| {
            let libc = interpreter.and_then(|_| {
                initfs
                    .find_metadata("/lib/libc.so.1")
                    .map(|file| file.data_offset)
            });
            spawn_initfs_image_with(
                image,
                entry.data_offset,
                interpreter,
                libc,
                path,
                options,
                cwd,
                fdmap,
                sys,
            )
        };
        match interpreter_path(image)? {
            Some(name) => {
                let loader = initfs.find_metadata(name).ok_or(SpawnError::NotFound)?;
                crate::sys::with_initfs_entry(loader, |data| {
                    spawn(Some((data, loader.data_offset)))
                })
                .map_err(SpawnError::Sys)?
            }
            None => spawn(None),
        }
    })
    .map_err(SpawnError::Sys)?
}

/// Spawn an initfs image and name the child before its first thread starts.
///
/// # Errors
/// [`SpawnError`] from the loader or a rejected `PROC_SET_COMMAND`.
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
pub fn spawn(
    initfs: &raven_initfs::Initfs<'_>,
    path: &str,
    options: &raven_spawn::SpawnOptions<'_>,
) -> Result<Handle, raven_spawn::SpawnError> {
    let mut sys = RtSys;
    match raven_spawn::spawn_with(initfs, path, options, &mut sys) {
        Err(raven_spawn::SpawnError::NotFound) => {
            // K176: after a root pivot the service executables (login, the shell and
            // their children) live on the mounted root, not in the bootstrap initfs.
            // Fall back to the file server for paths the initfs does not carry.
            #[cfg(feature = "alloc")]
            {
                let image = read_file_image(path)?;
                raven_spawn::spawn_image_with(&image, path, options, &mut sys)
            }
            #[cfg(not(feature = "alloc"))]
            {
                Err(raven_spawn::SpawnError::NotFound)
            }
        }
        other => other,
    }
}

#[cfg(feature = "alloc")]
pub use crate::spawn_attrs::*;

/// The pre-P9a runtime error enum, kept until its module is removed with the next
/// `raven-init` change. New code uses [`SpawnError`].
#[doc(hidden)]
pub type LegacySpawnError = crate::spawn_error::SpawnError;
