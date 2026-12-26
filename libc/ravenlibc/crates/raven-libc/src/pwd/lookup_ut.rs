// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Tests for the identity name decoder and the NSS policy path.

use super::*;
use alloc::collections::BTreeMap;
use alloc::string::String;
use core::cell::Cell;

struct FakeFiles {
    data: BTreeMap<String, Result<Vec<u8>, i32>>,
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
    fn read_file(&self, path: &str, _max: usize) -> Result<Vec<u8>, i32> {
        self.reads.set(self.reads.get().saturating_add(1));
        self.data.get(path).cloned().unwrap_or(Err(ENOENT))
    }
}

fn order(text: &[u8], db: Database) -> SourceList {
    Nsswitch::parse(text).policy(db)
}

#[test]
fn a_valid_identity_name_is_text() {
    assert_eq!(text(b"root"), Ok("root"));
    assert_eq!(text(b"user name"), Ok("user name"));
}

#[test]
fn a_non_utf8_identity_name_is_missing() {
    assert_eq!(text(&[0xff, 0xfe]), Err(ENOENT));
}

#[test]
fn policy_passwd_lookup_reads_files_when_listed() {
    let mut files = FakeFiles::new();
    files.put("/etc/passwd", b"alice:x:1000:1000::/:/usr/bin/sh\n");
    let order = order(b"passwd: files\n", Database::Passwd);
    let entry = passwd_by_name_in(&files, &order, "alice")
        .expect("lookup")
        .expect("alice");
    assert_eq!(entry.uid, 1000);
    assert_eq!(files.reads(), 1);
}

#[test]
fn policy_passwd_lookup_without_files_does_not_read() {
    let files = FakeFiles::new();
    let order = order(b"passwd: nis\n", Database::Passwd);
    assert_eq!(
        passwd_by_name_in(&files, &order, "alice").expect("lookup"),
        None
    );
    assert_eq!(files.reads(), 0);
}

#[test]
fn policy_group_lookup_without_files_does_not_read() {
    let files = FakeFiles::new();
    let order = order(b"group: nis\n", Database::Group);
    assert_eq!(group_by_gid_in(&files, &order, 100).expect("lookup"), None);
    assert_eq!(files.reads(), 0);
}

#[test]
fn policy_missing_passwd_database_uses_files() {
    let mut files = FakeFiles::new();
    files.put("/etc/passwd", b"alice:x:1000:1000::/:/usr/bin/sh\n");
    let order = order(b"hosts: files dns\n", Database::Passwd);
    assert!(
        passwd_by_name_in(&files, &order, "alice")
            .expect("lookup")
            .is_some()
    );
}
