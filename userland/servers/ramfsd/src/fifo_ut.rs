// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the FIFO pipe state.

use super::*;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

struct Fake {
    next: u32,
    readers: BTreeMap<u32, bool>,
    closed: Vec<u32>,
    rights: Vec<(u32, Rights)>,
    fail_dup: bool,
}

impl Fake {
    fn new() -> Self {
        Self {
            next: 1,
            readers: BTreeMap::new(),
            closed: Vec::new(),
            rights: Vec::new(),
            fail_dup: false,
        }
    }

    fn set_readers(&mut self, write: u32, present: bool) {
        self.readers.insert(write, present);
    }
}

impl FifoBackend for Fake {
    fn pipe(&mut self) -> Result<(Handle, Handle), Errno> {
        let read = Handle(self.next);
        let write = Handle(self.next + 1);
        self.next += 2;
        self.readers.insert(write.0, true);
        Ok((read, write))
    }

    fn dup(&mut self, handle: Handle, rights: Rights) -> Result<Handle, Errno> {
        if self.fail_dup {
            return Err(Errno::EMFILE);
        }
        self.rights.push((handle.0, rights));
        let duplicate = Handle(self.next);
        self.next += 1;
        Ok(duplicate)
    }

    fn close(&mut self, handle: Handle) {
        self.closed.push(handle.0);
    }

    fn readers_present(&mut self, write: Handle) -> Result<bool, Errno> {
        self.readers.get(&write.0).copied().ok_or(Errno::EBADF)
    }
}

#[test]
fn failed_first_dup_rolls_back_both_ends_and_retry_keeps_existing_writer() {
    let mut fifos = Fifos::new(Fake::new());
    fifos.backend.fail_dup = true;
    assert_eq!(fifos.open(7, true, false, false), Err(Errno::EMFILE));
    assert_eq!(fifos.backend.closed, [1, 2]);
    assert!(fifos.pipes.is_empty());
    fifos.backend.fail_dup = false;
    assert_eq!(fifos.open(7, false, true, false), Ok(Handle(5)));
    fifos.backend.fail_dup = true;
    assert_eq!(fifos.open(7, true, false, false), Err(Errno::EMFILE));
    fifos.backend.fail_dup = false;
    assert_eq!(fifos.open(7, true, false, false), Ok(Handle(6)));
    fifos.release(7);
    assert_eq!(fifos.backend.closed, [1, 2, 3, 4]);
}

#[test]
fn first_reader_drops_the_server_template() {
    let mut fifos = Fifos::new(Fake::new());
    let client = fifos.open(7, true, false, false).expect("reader");
    assert_eq!(client, Handle(3));
    let backend = &fifos.backend;
    assert_eq!(backend.closed, Vec::from([1]));
    assert_eq!(backend.rights, Vec::from([(1, CLIENT_READ)]));
}

#[test]
fn nonblocking_writer_without_a_reader_is_enxio() {
    let mut fifos = Fifos::new(Fake::new());
    let handle = fifos.open(7, false, true, true);
    assert_eq!(handle, Err(Errno::ENXIO));
    assert!(
        fifos.pipes.is_empty(),
        "failed open allocated a kernel pipe"
    );
}

#[test]
fn blocking_writer_without_a_reader_gets_a_write_end() {
    let mut fifos = Fifos::new(Fake::new());
    let handle = fifos.open(7, false, true, false).expect("writer");
    assert_eq!(handle, Handle(3));
    assert_eq!(fifos.backend.rights, Vec::from([(2, CLIENT_WRITE)]));
}

#[test]
fn reader_close_then_nonblocking_writer_is_enxio() {
    let mut fifos = Fifos::new(Fake::new());
    let reader = fifos.open(7, true, false, false).expect("reader");
    assert_eq!(reader, Handle(3));
    fifos.backend.set_readers(2, false);
    let write = fifos.open(7, false, true, true);
    assert_eq!(write, Err(Errno::ENXIO));
}

#[test]
fn second_concurrent_reader_is_ebusy() {
    let mut fifos = Fifos::new(Fake::new());
    let first = fifos.open(7, true, false, false).expect("reader");
    assert_eq!(first, Handle(3));
    let second = fifos.open(7, true, false, false);
    assert_eq!(second, Err(Errno::EBUSY));
}

#[test]
fn read_write_fifo_open_is_not_a_single_end() {
    let mut fifos = Fifos::new(Fake::new());
    let handle = fifos.open(7, true, true, false);
    assert_eq!(handle, Err(Errno::EOPNOTSUPP));
}
