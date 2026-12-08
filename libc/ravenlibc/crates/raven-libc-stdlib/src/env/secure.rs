// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `secure_getenv` and the process secure-execution record.
//!
//! The C start path captures `AT_SECURE` once, before any environment query can run, and
//! stores it here; `secure_getenv` and `getauxval(AT_SECURE)` read this one record. The rule is
//! FreeBSD `lib/libc/stdlib/getenv.c` (`secure_getenv` asks the process `issetugid` state).
//!
//! The decision uses the same contract as the dynamic loader (S882-LOADER-TRUST): the kernel's
//! `AT_SECURE` is authoritative when published, the published identity words decide when it is
//! absent, and a stack that carries neither is secure.

use core::sync::atomic::{AtomicBool, Ordering};

use super::table::EnvTable;

/// The captured `AT_SECURE` value.
///
/// The default is secure: a process that never ran the start capture published no security
/// metadata, which the loader contract treats as untrusted.
static AT_SECURE: AtomicBool = AtomicBool::new(true);

/// The secure-execution decision from the kernel's start-stack metadata.
#[must_use]
pub fn secure_from_aux(
    secure: Option<bool>,
    uid: Option<usize>,
    euid: Option<usize>,
    gid: Option<usize>,
    egid: Option<usize>,
) -> bool {
    match secure {
        Some(secure) => secure,
        None => match (uid, euid, gid, egid) {
            (Some(uid), Some(euid), Some(gid), Some(egid)) => uid != euid || gid != egid,
            _ => true,
        },
    }
}

/// Capture the process secure state; the start path calls this once.
pub fn capture_at_secure(secure: bool) {
    AT_SECURE.store(secure, Ordering::Release);
}

/// The captured state: `true` when the process must not trust the environment.
#[must_use]
pub fn at_secure() -> bool {
    AT_SECURE.load(Ordering::Acquire)
}

/// `secure_getenv(name, at_secure)`.
#[must_use]
pub fn secure_getenv(env: &EnvTable, name: &[u8], at_secure: bool) -> Option<&'static [u8]> {
    if at_secure { None } else { env.getenv(name) }
}

#[cfg(test)]
#[path = "secure_ut.rs"]
mod tests;
