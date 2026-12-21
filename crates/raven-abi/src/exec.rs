// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Opt-in actions in the `PROC_EXEC` close list.

/// Close-list words carry action bits above the low 32-bit native handle.
pub const EXEC_FLAG_FD_ACTIONS: u64 = 0x8;
/// Retire the native handle on commit.
pub const EXEC_FD_RELEASE: u64 = 1 << 32;
/// Drop POSIX process locks for a committed public descriptor close.
pub const EXEC_FD_UNLOCK: u64 = 1 << 33;

/// Mount policy denies executable images.
pub const MOUNT_NOEXEC: u32 = 1;
/// Mount policy suppresses set-ID transitions.
pub const MOUNT_NOSUID: u32 = 2;
/// Scheme open access bit for a held executable without public data access.
pub const OPEN_EXEC: u16 = 1 << 9;
