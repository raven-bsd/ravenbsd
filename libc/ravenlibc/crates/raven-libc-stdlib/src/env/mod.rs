// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `secure_getenv`, `clearenv` and the environment list.
//!
//! CLEANROOM: `secure_getenv` is the donor-free two-line rule
//! `if at_secure { None } else { getenv(n) }`; the shell captures `AT_SECURE` once at start
//! (`secure::capture_at_secure`) and the record is read by `secure_getenv`'s callers.
//! `clearenv` forgets the array but never frees the strings.

pub mod getenv;
pub mod putenv;
pub mod secure;
pub mod setenv;
pub mod table;
pub mod unsetenv;

pub use getenv::{getenv, getenv_r};
pub use putenv::putenv;
pub use secure::{at_secure, capture_at_secure, secure_from_aux, secure_getenv};
pub use setenv::setenv;
pub use table::{EnvTable, parts};
pub use unsetenv::unsetenv;

/// `clearenv`: drop every entry; the strings themselves are not freed (D-2).
pub fn clearenv(env: &mut EnvTable) {
    env.clearenv();
}

#[cfg(test)]
#[path = "mod_ut.rs"]
mod tests;
