// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Tests for the retained configuration snapshot and its reload policy.

use core::cell::{Cell, RefCell};

use super::*;

struct Files {
    data: RefCell<alloc::collections::BTreeMap<&'static str, Result<Vec<u8>, Errno>>>,
    reads: Cell<usize>,
}

impl Files {
    fn new() -> Self {
        Self {
            data: RefCell::new(alloc::collections::BTreeMap::new()),
            reads: Cell::new(0),
        }
    }

    fn put(&self, path: &'static str, bytes: &[u8]) {
        self.data.borrow_mut().insert(path, Ok(bytes.to_vec()));
    }

    fn fail(&self, path: &'static str, errno: Errno) {
        self.data.borrow_mut().insert(path, Err(errno));
    }
}

impl FileSource for Files {
    fn read_file(&self, path: &str, _max: usize) -> Result<Vec<u8>, Errno> {
        self.reads.set(self.reads.get().saturating_add(1));
        self.data
            .borrow()
            .get(path)
            .cloned()
            .unwrap_or(Err(raven_libc_abi::errno::ENOENT))
    }
}

#[test]
fn a_snapshot_returns_the_bytes_it_stored() {
    let snapshot = Snapshot::new();
    assert!(snapshot.write(b"nameserver 192.0.2.7\n"));
    assert_eq!(snapshot.read(), Some(b"nameserver 192.0.2.7\n".to_vec()));
}

#[test]
fn a_snapshot_is_loaded_once_within_the_reload_delay() {
    let files = Files::new();
    files.put("/etc/resolv.conf", b"nameserver 192.0.2.7\n");
    let snapshot = Snapshot::new();
    let first = load(&snapshot, &files, "/etc/resolv.conf", 1024, 1_000).unwrap();
    let second = load(&snapshot, &files, "/etc/resolv.conf", 1024, 1_000 + 14_999).unwrap();
    assert_eq!(first, b"nameserver 192.0.2.7\n");
    assert_eq!(second, first);
    assert_eq!(files.reads.get(), 1);
}

#[test]
fn a_snapshot_reloads_after_the_delay() {
    let files = Files::new();
    files.put("/etc/resolv.conf", b"nameserver 192.0.2.7\n");
    let snapshot = Snapshot::new();
    let _ = load(&snapshot, &files, "/etc/resolv.conf", 1024, 1_000).unwrap();
    files.put("/etc/resolv.conf", b"nameserver 192.0.2.8\n");
    let reloaded = load(
        &snapshot,
        &files,
        "/etc/resolv.conf",
        1024,
        1_000 + RELOAD_DELAY_MS,
    )
    .unwrap();
    assert_eq!(reloaded, b"nameserver 192.0.2.8\n");
    assert_eq!(files.reads.get(), 2);
}

#[test]
fn a_failed_reload_keeps_the_previous_snapshot() {
    let files = Files::new();
    files.put("/etc/hosts", b"192.0.2.1 server\n");
    let snapshot = Snapshot::new();
    let first = load(&snapshot, &files, "/etc/hosts", 1024, 0).unwrap();
    files.fail("/etc/hosts", raven_libc_abi::errno::EACCES);
    let second = load(
        &snapshot,
        &files,
        "/etc/hosts",
        1024,
        1_000 + RELOAD_DELAY_MS,
    )
    .unwrap();
    assert_eq!(second, first);
    assert_eq!(files.reads.get(), 2);
}
