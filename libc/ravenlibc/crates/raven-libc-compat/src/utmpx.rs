// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `utmpx` stubs (donor-map 15 T4, 02 P52, doc 15 4.6).
//!
//! Raven has no `utmp` database; sessions live in `procd`. `setutxent`/`endutxent` succeed,
//! every `getutx*` returns `None` (the shell sets `ENOENT`), `pututxline` returns its argument
//! and stores nothing, and `updwtmpx` is a no-op. The behaviour was read from
//! `musl:src/legacy/utmpx.c` (52 lines, MIT via `musl/COPYRIGHT`; STUDY, not copied).

/// `setutxent`: succeeds and does nothing.
pub fn setutxent() {}

/// `endutxent`: succeeds and does nothing.
pub fn endutxent() {}

/// `getutxent`: always `None`; the shell sets `ENOENT`.
#[must_use]
pub fn getutxent() -> Option<()> {
    None
}

/// `getutxid`: always `None`.
#[must_use]
pub fn getutxid(_id: &[u8]) -> Option<()> {
    None
}

/// `getutxline`: always `None`.
#[must_use]
pub fn getutxline(_line: &[u8]) -> Option<()> {
    None
}

/// `pututxline`: returns its argument and stores nothing (the shell returns the pointer).
#[must_use]
pub fn pututxline(line: &[u8]) -> &[u8] {
    line
}

/// `setutent`: the legacy spelling of `setutxent`.
pub fn setutent() {
    setutxent();
}

/// `endutent`: the legacy spelling of `endutxent`.
pub fn endutent() {
    endutxent();
}

/// `getutent`: the legacy spelling of `getutxent`; always `None`.
#[must_use]
pub fn getutent() -> Option<()> {
    getutxent()
}

/// `getutline`: the legacy spelling of `getutxline`; always `None`.
#[must_use]
pub fn getutline(_line: &[u8]) -> Option<()> {
    getutxline(_line)
}

/// `pututline`: the legacy spelling of `pututxline`; returns its argument.
#[must_use]
pub fn pututline(line: &[u8]) -> &[u8] {
    pututxline(line)
}

/// The extended active-sessions database.
pub const UTXDB_ACTIVE: i32 = 0;
/// The extended last-login database.
pub const UTXDB_LASTLOGIN: i32 = 1;
/// The extended login-log database.
pub const UTXDB_LOG: i32 = 2;

static SELECTED_UTXDB: core::sync::atomic::AtomicI32 =
    core::sync::atomic::AtomicI32::new(UTXDB_ACTIVE);

/// `setutxdb`: select the extended database.
///
/// FreeBSD `lib/libc/gen/getutxent.c` opens the named database and rejects an
/// unknown `db` with `EINVAL`. Raven's utmpx backend is the established empty
/// stub, so the valid selection is recorded and no file is opened; every
/// `getutx*` still returns `None`. That is the same backend contract as
/// `setutxent`/`getutxent`.
#[must_use]
pub fn setutxdb(db: i32) -> bool {
    if !(UTXDB_ACTIVE..=UTXDB_LOG).contains(&db) {
        return false;
    }
    SELECTED_UTXDB.store(db, core::sync::atomic::Ordering::Relaxed);
    true
}

/// The selected extended database.
#[must_use]
pub fn selected_utxdb() -> i32 {
    SELECTED_UTXDB.load(core::sync::atomic::Ordering::Relaxed)
}

/// `login`: no-op over the empty utmp database.
///
/// NetBSD `lib/libutil/login.c` writes the record to `_PATH_UTMP` and
/// `_PATH_WTMP`. Raven has no utmp database (sessions live in `procd`) and
/// every reader is the established stub, so writing a file no reader consults
/// would be a fabricated database; the port is the no-op that matches the
/// backend.
pub fn login(_ut: &[u8]) {}

/// `logout`: no-op, returning 0.
///
/// NetBSD `lib/libutil/logout.c` clears the matching entry and returns 0 when
/// `_PATH_UTMP` cannot be opened; the empty backend has no entry to clear.
#[must_use]
pub fn logout(_line: &[u8]) -> i32 {
    0
}

/// `logwtmp`: no-op over the empty wtmp database.
pub fn logwtmp(_line: &[u8], _name: &[u8], _host: &[u8]) {}

/// `updwtmp`: no-op over the empty wtmp database (the `updwtmpx` contract).
pub fn updwtmp(_file: &[u8], _ut: &[u8]) {}

/// `updwtmpx`: a no-op.
pub fn updwtmpx(_file: &[u8], _line: &[u8]) {}

/// The ticket's `pututxline_is_noop` probe: `true`, nothing is stored.
#[must_use]
pub fn pututxline_is_noop() -> bool {
    true
}

#[cfg(test)]
#[path = "utmpx_ut.rs"]
mod tests;
