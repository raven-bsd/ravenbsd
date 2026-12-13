// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The four lookups and the two enumerations over C51's plain-file source. `FilesSource` is
//! created per call (no cache, C51); the error type is the positive C `errno`. The two source
//! traits share the method names, so every call is trait-qualified.

use alloc::vec::Vec;

use raven_libc_abi::errno::ENOENT;
use raven_libc_nss::{Database, FileSource, SourceList};
use raven_libc_pwd::{Group, GroupSource, Passwd, PasswdSource, PolicySource};

use super::source::ShellFiles;

/// The positive `errno` of a C string that is not UTF-8.
fn text(value: &[u8]) -> Result<&str, i32> {
    core::str::from_utf8(value).map_err(|_| ENOENT)
}

/// The monotonic clock in milliseconds for the retained NSS snapshot.
fn monotonic_ms() -> u64 {
    match crate::time::sys::monotonic_now() {
        Some(time) => {
            let secs = u64::try_from(time.tv_sec).unwrap_or(0);
            let nanos = u64::try_from(time.tv_nsec).unwrap_or(0);
            secs.saturating_mul(1_000).saturating_add(nanos / 1_000_000)
        }
        None => 0,
    }
}

/// The effective source list for `db` from the retained `nsswitch.conf` snapshot.
fn policy(db: Database) -> SourceList {
    raven_libc_nss::load_cached(&ShellFiles, monotonic_ms()).policy(db)
}

/// `getpwnam`'s lookup.
pub(crate) fn passwd_by_name(name: &[u8]) -> Result<Option<Passwd>, i32> {
    let name = text(name)?;
    passwd_by_name_in(&ShellFiles, &policy(Database::Passwd), name)
}

fn passwd_by_name_in(
    fs: &impl FileSource,
    order: &SourceList,
    name: &str,
) -> Result<Option<Passwd>, i32> {
    let source = PolicySource::new(fs, *order);
    PasswdSource::by_name(&source, name)
}

/// `getpwuid`'s lookup.
pub(crate) fn passwd_by_uid(uid: u32) -> Result<Option<Passwd>, i32> {
    passwd_by_uid_in(&ShellFiles, &policy(Database::Passwd), uid)
}

fn passwd_by_uid_in(
    fs: &impl FileSource,
    order: &SourceList,
    uid: u32,
) -> Result<Option<Passwd>, i32> {
    let source = PolicySource::new(fs, *order);
    PasswdSource::by_uid(&source, uid)
}

/// `getpwent`'s list.
pub(crate) fn passwd_entries() -> Result<Vec<Passwd>, i32> {
    passwd_entries_in(&ShellFiles, &policy(Database::Passwd))
}

fn passwd_entries_in(fs: &impl FileSource, order: &SourceList) -> Result<Vec<Passwd>, i32> {
    let source = PolicySource::new(fs, *order);
    PasswdSource::entries(&source)
}

/// `getgrnam`'s lookup.
pub(crate) fn group_by_name(name: &[u8]) -> Result<Option<Group>, i32> {
    let name = text(name)?;
    group_by_name_in(&ShellFiles, &policy(Database::Group), name)
}

fn group_by_name_in(
    fs: &impl FileSource,
    order: &SourceList,
    name: &str,
) -> Result<Option<Group>, i32> {
    let source = PolicySource::new(fs, *order);
    GroupSource::by_name(&source, name)
}

/// `getgrgid`'s lookup.
pub(crate) fn group_by_gid(gid: u32) -> Result<Option<Group>, i32> {
    group_by_gid_in(&ShellFiles, &policy(Database::Group), gid)
}

fn group_by_gid_in(
    fs: &impl FileSource,
    order: &SourceList,
    gid: u32,
) -> Result<Option<Group>, i32> {
    let source = PolicySource::new(fs, *order);
    GroupSource::by_gid(&source, gid)
}

/// `getgrent`'s list.
pub(crate) fn group_entries() -> Result<Vec<Group>, i32> {
    group_entries_in(&ShellFiles, &policy(Database::Group))
}

fn group_entries_in(fs: &impl FileSource, order: &SourceList) -> Result<Vec<Group>, i32> {
    let source = PolicySource::new(fs, *order);
    GroupSource::entries(&source)
}

#[cfg(test)]
#[path = "lookup_ut.rs"]
mod tests;
