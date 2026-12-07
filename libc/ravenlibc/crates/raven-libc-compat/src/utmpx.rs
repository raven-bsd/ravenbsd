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

/// `updwtmpx`: a no-op.
pub fn updwtmpx(_file: &[u8], _line: &[u8]) {}

/// The selected utmp database path (NetBSD `utfile[MAXPATHLEN]`).
static mut UTFILE: [u8; 1024] = [0; 1024];
/// Length of the selected path, excluding the NUL.
static mut UTFILE_LEN: usize = 0;

/// `utmpname`: select the legacy utmp database path.
///
/// NetBSD `lib/libc/gen/utmp.c`: the name must fit `MAXPATHLEN` and must not end
/// in `x` (that spelling is the utmpx database); the selection closes the
/// current stream.
#[must_use]
pub fn utmp_name(name: &[u8]) -> bool {
    if name.is_empty() || name.len() >= 1024 || name[name.len() - 1] == b'x' {
        return false;
    }
    // SAFETY: one process-wide selection buffer; the shell is single-threaded until C57.
    unsafe {
        let file = &mut *(&raw mut UTFILE);
        file[..name.len()].copy_from_slice(name);
        file[name.len()] = 0;
        UTFILE_LEN = name.len();
    }
    endutent();
    true
}

/// The selected utmp database path, without the NUL.
#[must_use]
pub fn utmp_file() -> &'static [u8] {
    // SAFETY: the buffer and length are written only by `utmp_name`.
    unsafe { core::slice::from_raw_parts((&raw const UTFILE).cast::<u8>(), UTFILE_LEN) }
}

/// The ticket's `pututxline_is_noop` probe: `true`, nothing is stored.
#[must_use]
pub fn pututxline_is_noop() -> bool {
    true
}

#[cfg(test)]
#[path = "utmpx_ut.rs"]
mod tests;
