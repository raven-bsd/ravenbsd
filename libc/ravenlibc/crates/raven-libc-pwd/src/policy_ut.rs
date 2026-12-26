// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the `nsswitch.conf` policy over the user databases.

use super::*;
use alloc::collections::BTreeMap;
use alloc::string::String;
use core::cell::Cell;
use raven_libc_abi::errno::ENOENT;
use raven_libc_nss::{Database, Nsswitch};

struct FakeFiles {
    data: BTreeMap<String, Result<Vec<u8>, Errno>>,
    reads: Cell<usize>,
}

impl FakeFiles {
    fn new() -> Self {
        Self {
            data: BTreeMap::new(),
            reads: Cell::new(0),
        }
    }

    fn put(&mut self, path: &str, bytes: &[u8]) {
        self.data.insert(path.to_string(), Ok(bytes.to_vec()));
    }

    fn reads(&self) -> usize {
        self.reads.get()
    }
}

impl FileSource for FakeFiles {
    fn read_file(&self, path: &str, _max: usize) -> Result<Vec<u8>, Errno> {
        self.reads.set(self.reads.get().saturating_add(1));
        self.data.get(path).cloned().unwrap_or(Err(ENOENT))
    }
}

fn policy(text: &[u8], db: Database) -> SourceList {
    Nsswitch::parse(text).policy(db)
}

#[test]
fn policy_source_reads_files_when_files_is_listed() {
    let mut files = FakeFiles::new();
    files.put(
        "/etc/passwd",
        b"alice:x:1000:1000:Alice:/home/alice:/usr/bin/sh\n",
    );
    let source = PolicySource::new(&files, policy(b"passwd: files\n", Database::Passwd));
    let entry = PasswdSource::by_name(&source, "alice")
        .expect("lookup")
        .expect("alice");
    assert_eq!(entry.uid, 1000);
    assert_eq!(files.reads(), 1);
}

#[test]
fn policy_source_does_not_read_files_when_the_database_excludes_files() {
    let files = FakeFiles::new();
    let source = PolicySource::new(&files, policy(b"passwd: nis\n", Database::Passwd));
    assert_eq!(
        PasswdSource::by_name(&source, "alice").expect("lookup"),
        None
    );
    assert_eq!(files.reads(), 0);
}

#[test]
fn policy_source_keeps_the_missing_file_error() {
    let files = FakeFiles::new();
    let source = PolicySource::new(&files, policy(b"passwd: files\n", Database::Passwd));
    assert_eq!(PasswdSource::entries(&source), Err(ENOENT));
}

#[test]
fn policy_source_entries_returns_the_files_entries() {
    let mut files = FakeFiles::new();
    files.put("/etc/group", b"users:x:100:alice,bob\n");
    let source = PolicySource::new(&files, policy(b"group: files\n", Database::Group));
    let entries = GroupSource::entries(&source).expect("entries");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].gid, 100);
}

#[test]
fn policy_source_keeps_the_group_order_for_a_listed_source() {
    let files = FakeFiles::new();
    let source = PolicySource::new(&files, policy(b"group: nis files\n", Database::Group));
    assert_eq!(source.order().len(), 2);
}
