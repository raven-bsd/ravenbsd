// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Real-file tests for the `utmp`/`wtmp`/`utmpx` backend.
//!
//! Every test creates a database under a fresh temporary directory and goes
//! through the same read/write/lock calls the shell uses, so a deleted write,
//! match or erase is observable instead of hidden by an in-memory fake.

#![allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::byte_char_slices,
    clippy::field_reassign_with_default,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented
)]

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use raven_libc_abi::errno::{EACCES, ENOENT, Errno};

use super::*;
use crate::seams::UtmpIo;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TestIo {
    dir: PathBuf,
    next: i32,
    files: BTreeMap<i32, (File, Vec<u8>)>,
    locked: bool,
    now: (i64, i64),
    pid: i32,
    calls: Vec<&'static str>,
    size_failures: u32,
    lock_failures: u32,
    short_writes: u32,
}

impl TestIo {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "raven-utmpx-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self {
            dir,
            next: 1,
            files: BTreeMap::new(),
            locked: false,
            now: (1_700_000_000, 123_456),
            pid: 4_242,
            calls: Vec::new(),
            size_failures: 0,
            lock_failures: 0,
            short_writes: 0,
        }
    }

    fn path_of(&self, path: &[u8]) -> PathBuf {
        let relative = path.strip_prefix(b"/").unwrap_or(path);
        let mut out = self.dir.clone();
        for part in relative.split(|byte| *byte == b'/') {
            if !part.is_empty() {
                out.push(String::from_utf8_lossy(part).as_ref());
            }
        }
        out
    }

    fn contents(&self, path: &[u8]) -> Vec<u8> {
        std::fs::read(self.path_of(path)).unwrap_or_default()
    }

    fn exists(&self, path: &[u8]) -> bool {
        self.path_of(path).exists()
    }
}

impl Drop for TestIo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl UtmpIo for TestIo {
    fn open(
        &mut self,
        path: &[u8],
        read: bool,
        write: bool,
        create: bool,
        append: bool,
    ) -> Result<i32, Errno> {
        let full = self.path_of(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).map_err(|_| Errno(EACCES as u16))?;
        }
        let mut options = OpenOptions::new();
        options.read(read).write(write || append).create(create);
        if append {
            options.append(true);
        }
        let file = options.open(&full).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Errno(ENOENT as u16)
            } else {
                Errno(EACCES as u16)
            }
        })?;
        let handle = self.next;
        self.next += 1;
        self.files.insert(handle, (file, path.to_vec()));
        Ok(handle)
    }

    fn read_at(&mut self, handle: i32, offset: u64, out: &mut [u8]) -> Result<usize, Errno> {
        self.calls.push("read_at");
        let (file, _) = self.files.get(&handle).ok_or(Errno(9))?;
        file.read_at(out, offset).map_err(|_| Errno(EACCES as u16))
    }

    fn write_at(&mut self, handle: i32, offset: u64, data: &[u8]) -> Result<usize, Errno> {
        self.calls.push("write_at");
        if self.short_writes > 0 {
            self.short_writes -= 1;
            // The donor's `write` can return a short count; write half the record.
            let partial = &data[..min(data.len(), 16)];
            let (file, _) = self.files.get(&handle).ok_or(Errno(9))?;
            return file
                .write_at(partial, offset)
                .map_err(|_| Errno(EACCES as u16));
        }
        let (file, _) = self.files.get(&handle).ok_or(Errno(9))?;
        file.write_at(data, offset)
            .map_err(|_| Errno(EACCES as u16))
    }

    fn size(&mut self, handle: i32) -> Result<u64, Errno> {
        self.calls.push("size");
        if self.size_failures > 0 {
            self.size_failures -= 1;
            return Err(Errno(EACCES as u16));
        }
        let (file, _) = self.files.get(&handle).ok_or(Errno(9))?;
        file.metadata()
            .map(|meta| meta.len())
            .map_err(|_| Errno(EACCES as u16))
    }

    fn truncate(&mut self, handle: i32, len: u64) -> Result<(), Errno> {
        let (file, _) = self.files.get(&handle).ok_or(Errno(9))?;
        file.set_len(len).map_err(|_| Errno(EACCES as u16))
    }

    fn sync(&mut self, handle: i32) -> Result<(), Errno> {
        let (file, _) = self.files.get(&handle).ok_or(Errno(9))?;
        file.sync_all().map_err(|_| Errno(EACCES as u16))
    }

    fn lock(&mut self, _handle: i32) -> Result<(), Errno> {
        self.calls.push("lock");
        if self.lock_failures > 0 {
            self.lock_failures -= 1;
            return Err(Errno(EACCES as u16));
        }
        if self.locked {
            return Err(Errno(11));
        }
        self.locked = true;
        Ok(())
    }

    fn unlock(&mut self, _handle: i32) -> Result<(), Errno> {
        self.calls.push("unlock");
        self.locked = false;
        Ok(())
    }

    fn close(&mut self, handle: i32) {
        self.files.remove(&handle);
    }

    fn now(&mut self) -> (i64, i64) {
        self.now
    }
}

impl UtmpCaller for TestIo {
    fn caller_pid(&mut self) -> i32 {
        self.pid
    }
}

fn user_record(line: &[u8], id: [u8; 4], user: &[u8]) -> Utmp {
    let mut record = Utmp::with_type(USER_PROCESS);
    copy_field(&mut record.ut_line, line);
    record.ut_id = id;
    copy_field(&mut record.ut_user, user);
    copy_field(&mut record.ut_host, b"host.example");
    record.ut_pid = 42;
    record
}

fn user_record_x(line: &[u8], id: [u8; 4], user: &[u8]) -> Utmpx {
    let mut record = Utmpx::with_type(USER_PROCESS);
    copy_field(&mut record.ut_line, line);
    record.ut_id = id;
    copy_field(&mut record.ut_user, user);
    copy_field(&mut record.ut_host, b"host.example");
    record.ut_pid = 42;
    record
}

#[test]
fn shipped_layouts_are_the_header_sizes_and_offsets() {
    assert_eq!(core::mem::size_of::<Utmp>(), 384);
    assert_eq!(core::mem::size_of::<Utmpx>(), 400);
    assert_eq!(core::mem::offset_of!(Utmp, ut_line), 8);
    assert_eq!(core::mem::offset_of!(Utmp, ut_id), 40);
    assert_eq!(core::mem::offset_of!(Utmp, ut_user), 44);
    assert_eq!(core::mem::offset_of!(Utmp, ut_host), 76);
    assert_eq!(core::mem::offset_of!(Utmp, ut_tv), 340);
    assert_eq!(core::mem::offset_of!(Utmpx, ut_line), 8);
    assert_eq!(core::mem::offset_of!(Utmpx, ut_id), 40);
    assert_eq!(core::mem::offset_of!(Utmpx, ut_user), 44);
    assert_eq!(core::mem::offset_of!(Utmpx, ut_host), 76);
    assert_eq!(core::mem::offset_of!(Utmpx, ut_tv), 344);
}

#[test]
fn encode_decode_round_trips_every_field() {
    let record = user_record(b"ttyv0", *b"t0\0\0", b"alice");
    let decoded = Utmp::decode(&record.encode()).unwrap();
    assert_eq!(decoded, record);

    let record = user_record_x(b"ttyv0", *b"t0\0\0", b"alice");
    let decoded = Utmpx::decode(&record.encode()).unwrap();
    assert_eq!(decoded, record);
}

#[test]
fn legacy_write_read_and_update_in_place() {
    let mut io = TestIo::new();
    let mut db = UtmpDb::new();
    let record = user_record(b"ttyv0", *b"t0\0\0", b"alice");
    db.legacy.pututline(&mut io, &record).unwrap();

    db.legacy.setutent();
    let first = db.legacy.getutent(&mut io).unwrap().unwrap();
    assert_eq!(first.ut_user[..5], *b"alice");
    assert_eq!(first.ut_line[..5], *b"ttyv0");
    assert!(db.legacy.getutent(&mut io).unwrap().is_none());
    db.legacy.end(&mut io);

    // The same ut_id updates the one record; it does not append a second one.
    let updated = user_record(b"ttyv0", *b"t0\0\0", b"bob");
    db.legacy.pututline(&mut io, &updated).unwrap();
    let bytes = io.contents(PATH_UTMP);
    assert_eq!(bytes.len(), UTMP_SIZE);
    db.legacy.setutent();
    let read = db.legacy.getutent(&mut io).unwrap().unwrap();
    assert_eq!(read.ut_user[..3], *b"bob");
    db.legacy.end(&mut io);
}

#[test]
fn legacy_getutid_and_getutline_match_the_donor_keys() {
    let mut io = TestIo::new();
    let mut db = UtmpDb::new();
    let alpha = user_record(b"ttyv0", *b"a0\0\0", b"alice");
    let beta = user_record(b"ttyv1", *b"b0\0\0", b"bob");
    db.legacy.pututline(&mut io, &alpha).unwrap();
    db.legacy.pututline(&mut io, &beta).unwrap();

    db.legacy.setutent();
    let mut key = Utmp::with_type(USER_PROCESS);
    key.ut_id = *b"b0\0\0";
    let by_id = db.legacy.getutid(&mut io, &key).unwrap().unwrap();
    assert_eq!(by_id.ut_user[..3], *b"bob");
    db.legacy.end(&mut io);

    db.legacy.setutent();
    let mut line = Utmp::with_type(USER_PROCESS);
    copy_field(&mut line.ut_line, b"ttyv0");
    let by_line = db.legacy.getutline(&mut io, &line).unwrap().unwrap();
    assert_eq!(by_line.ut_user[..5], *b"alice");
    db.legacy.end(&mut io);
}

#[test]
fn utmpx_write_read_update_and_match() {
    let mut io = TestIo::new();
    let mut db = UtmpDb::new();
    let mut path = Vec::new();
    path.extend_from_slice(b"/var/run/utmpx");
    assert!(db.utmpx.set_name(&mut io, &path));

    let alpha = user_record_x(b"ttyv0", *b"a0\0\0", b"alice");
    let beta = user_record_x(b"ttyv1", *b"b0\0\0", b"bob");
    db.utmpx.pututxline(&mut io, &alpha).unwrap();
    db.utmpx.pututxline(&mut io, &beta).unwrap();

    db.utmpx.setutxent();
    let first = db.utmpx.getutxent(&mut io).unwrap().unwrap();
    assert_eq!(first.ut_user[..5], *b"alice");
    let second = db.utmpx.getutxent(&mut io).unwrap().unwrap();
    assert_eq!(second.ut_user[..3], *b"bob");
    assert!(db.utmpx.getutxent(&mut io).unwrap().is_none());
    db.utmpx.end(&mut io);

    db.utmpx.setutxent();
    let mut key = Utmpx::with_type(USER_PROCESS);
    key.ut_id = *b"b0\0\0";
    assert_eq!(
        db.utmpx.getutxid(&mut io, &key).unwrap().unwrap().ut_user[..3],
        *b"bob"
    );
    db.utmpx.end(&mut io);

    db.utmpx.setutxent();
    let mut line = Utmpx::with_type(USER_PROCESS);
    copy_field(&mut line.ut_line, b"ttyv0");
    assert_eq!(
        db.utmpx
            .getutxline(&mut io, &line)
            .unwrap()
            .unwrap()
            .ut_user[..5],
        *b"alice"
    );
    db.utmpx.end(&mut io);

    db.utmpx.setutxent();
    assert_eq!(
        db.utmpx
            .getutxuser(&mut io, b"bob")
            .unwrap()
            .unwrap()
            .ut_line[..5],
        *b"ttyv1"
    );
    db.utmpx.end(&mut io);

    // Same ut_id updates in place.
    let updated = user_record_x(b"ttyv0", *b"a0\0\0", b"carol");
    db.utmpx.pututxline(&mut io, &updated).unwrap();
    assert_eq!(io.contents(b"/var/run/utmpx").len(), UTMPX_SIZE * 2);
    db.utmpx.setutxent();
    let first = db.utmpx.getutxent(&mut io).unwrap().unwrap();
    assert_eq!(first.ut_user[..5], *b"carol");
    db.utmpx.end(&mut io);
}

#[test]
fn wtmp_append_and_logout_erase() {
    let mut io = TestIo::new();
    let mut db = UtmpDb::new();
    let record = user_record(b"ttyv0", *b"t0\0\0", b"alice");
    db.login(&mut io, &record);
    assert_eq!(io.contents(PATH_WTMP).len(), UTMP_SIZE);
    assert!(io.exists(PATH_UTMP));

    db.legacy.setutent();
    let active = db.legacy.getutent(&mut io).unwrap().unwrap();
    assert_eq!(active.ut_user[..5], *b"alice");
    db.legacy.end(&mut io);

    // logwtmp is the donor append with line/name/host and the caller clock.
    db.logwtmp(&mut io, b"ttyv0", b"alice", b"host.example");
    assert_eq!(io.contents(PATH_WTMP).len(), UTMP_SIZE * 2);

    assert_eq!(db.logout(&mut io, b"ttyv0"), 1);
    db.legacy.setutent();
    let erased = db.legacy.getutent(&mut io).unwrap().unwrap();
    assert_eq!(erased.ut_user, [0u8; UT_NAMESIZE]);
    assert_eq!(erased.ut_host, [0u8; UT_HOSTSIZE]);
    assert_eq!(erased.ut_tv.tv_sec, io.now.0 as i32);
    db.legacy.end(&mut io);
    assert_eq!(db.logout(&mut io, b"ttyv9"), 0);
}

#[test]
fn updwtmp_and_updwtmpx_append_the_given_record() {
    let mut io = TestIo::new();
    let mut db = UtmpDb::new();
    let record = user_record(b"ttyv0", *b"t0\0\0", b"alice");
    assert!(db.updwtmp(&mut io, b"/var/log/wtmp", &record));
    assert_eq!(io.contents(b"/var/log/wtmp").len(), UTMP_SIZE);

    let record = user_record_x(b"ttyv0", *b"t0\0\0", b"alice");
    assert!(db.updwtmpx(&mut io, b"/var/log/wtmpx", &record));
    assert_eq!(io.contents(b"/var/log/wtmpx").len(), UTMPX_SIZE);
}

#[test]
fn wtmp_short_write_restores_the_previous_length() {
    let mut io = TestIo::new();
    let mut db = UtmpDb::new();
    let first = user_record(b"ttyv0", *b"t0\0\0", b"alice");
    assert!(db.updwtmp(&mut io, PATH_WTMP, &first));
    assert_eq!(io.contents(PATH_WTMP).len(), UTMP_SIZE);

    // NetBSD logwtmp.c:71-72 restores the pre-append length when the record write is short.
    io.short_writes = 1;
    let second = user_record(b"ttyv1", *b"t1\0\0", b"bob");
    assert!(!db.updwtmp(&mut io, PATH_WTMP, &second));
    let bytes = io.contents(PATH_WTMP);
    assert_eq!(
        bytes.len(),
        UTMP_SIZE,
        "a short wtmp write left a partial record"
    );
    assert_eq!(Utmp::decode(&bytes[..UTMP_SIZE]).unwrap(), first);

    // updwtmpx is the same append with the extended record size.
    let first = user_record_x(b"ttyv0", *b"t0\0\0", b"alice");
    assert!(db.updwtmpx(&mut io, PATH_UTX_LOG, &first));
    assert_eq!(io.contents(PATH_UTX_LOG).len(), UTMPX_SIZE);
    io.short_writes = 1;
    let second = user_record_x(b"ttyv1", *b"t1\0\0", b"bob");
    assert!(!db.updwtmpx(&mut io, PATH_UTX_LOG, &second));
    let bytes = io.contents(PATH_UTX_LOG);
    assert_eq!(
        bytes.len(),
        UTMPX_SIZE,
        "a short wtmpx write left a partial record"
    );
    assert_eq!(Utmpx::decode(&bytes[..UTMPX_SIZE]).unwrap(), first);
}

#[test]
fn utmpxname_requires_the_x_spelling_and_utmpname_rejects_it() {
    let mut io = TestIo::new();
    let mut db = UtmpDb::new();
    assert!(db.utmpx.set_name(&mut io, b"/var/run/utmpx"));
    assert!(!db.utmpx.set_name(&mut io, b"/var/run/utmp"));
    assert!(db.legacy.set_name(&mut io, b"/var/run/utmp"));
    assert!(!db.legacy.set_name(&mut io, b"/var/run/utmpx"));
}

#[test]
fn setutxdb_rejects_unknown_and_misaligned_databases() {
    let mut io = TestIo::new();
    let mut db = UtmpDb::new();
    assert_eq!(
        db.utmpx.setutxdb(&mut io, 9, None),
        Err(Errno(raven_libc_abi::errno::EINVAL as u16))
    );

    let path = b"/var/run/shortx";
    let fd = io.open(path, false, true, true, false).unwrap();
    io.write_at(fd, 0, &[0u8; 3]).unwrap();
    io.close(fd);
    assert_eq!(
        db.utmpx.setutxdb(&mut io, UTXDB_ACTIVE, Some(path)),
        Err(Errno(raven_libc_abi::errno::EFTYPE as u16))
    );

    let record = user_record_x(b"ttyv0", *b"t0\0\0", b"alice");
    let valid = b"/var/run/validx";
    assert!(db.updwtmpx(&mut io, valid, &record));
    assert_eq!(
        db.utmpx.setutxdb(&mut io, UTXDB_ACTIVE, Some(valid)),
        Ok(())
    );
}

#[test]
fn wtmp_and_logout_carry_the_abi_record_type() {
    let mut io = TestIo::new();
    let mut db = UtmpDb::new();

    db.logwtmp(&mut io, b"ttyv0", b"alice", b"host.example");
    let bytes = io.contents(PATH_WTMP);
    assert_eq!(bytes.len(), UTMP_SIZE);
    let wtmp = Utmp::decode(&bytes[..UTMP_SIZE]).unwrap();
    assert_eq!(wtmp.ut_type, USER_PROCESS);
    assert_eq!(wtmp.ut_pid, io.pid);
    assert_eq!(wtmp.ut_line[..6], *b"ttyv0\0");
    assert_eq!(wtmp.ut_user[..5], *b"alice");
    assert_eq!(wtmp.ut_host[..12], *b"host.example");
    assert_eq!(wtmp.ut_tv.tv_sec, io.now.0 as i32);
    assert_eq!(wtmp.ut_tv.tv_usec, io.now.1 as i32);

    let mut login = user_record(b"ttyv0", *b"t0\0\0", b"alice");
    login.ut_pid = io.pid;
    db.login(&mut io, &login);
    assert_eq!(db.logout(&mut io, b"ttyv0"), 1);
    let bytes = io.contents(PATH_UTMP);
    let logged_out = Utmp::decode(&bytes[..UTMP_SIZE]).unwrap();
    assert_eq!(logged_out.ut_type, DEAD_PROCESS);
    assert_eq!(logged_out.ut_user, [0u8; UT_NAMESIZE]);
    assert_eq!(logged_out.ut_host, [0u8; UT_HOSTSIZE]);
    assert_eq!(logged_out.ut_tv.tv_sec, io.now.0 as i32);
}

#[test]
fn an_error_in_size_or_lock_closes_the_descriptor() {
    let mut io = TestIo::new();
    let mut db = UtmpDb::new();
    let record = user_record(b"ttyv0", *b"t0\0\0", b"alice");
    let record_x = user_record_x(b"ttyv0", *b"t0\0\0", b"alice");
    assert!(db.updwtmp(&mut io, PATH_UTMP, &record));
    assert!(db.updwtmpx(&mut io, PATH_UTMPX, &record_x));

    // open_read: a size error after open must close the descriptor.
    io.size_failures = 1;
    db.legacy.setutent();
    assert!(db.legacy.getutent(&mut io).is_err());
    assert!(io.files.is_empty(), "legacy open_read leaked a descriptor");

    // advance: a size error after open must close the descriptor.
    io.size_failures = 1;
    db.utmpx.setutxent();
    assert!(db.utmpx.getutxent(&mut io).is_err());
    assert!(io.files.is_empty(), "utmpx advance leaked a descriptor");

    // setutxdb: a size error after open must close the descriptor.
    io.size_failures = 1;
    assert!(db.utmpx.setutxdb(&mut io, UTXDB_ACTIVE, None).is_err());
    assert!(io.files.is_empty(), "setutxdb leaked a descriptor");

    // pututline: a size error or a lock error must close the descriptor.
    io.size_failures = 1;
    assert!(db.legacy.pututline(&mut io, &record).is_err());
    assert!(
        io.files.is_empty(),
        "pututline size error leaked a descriptor"
    );
    io.lock_failures = 1;
    assert!(db.legacy.pututline(&mut io, &record).is_err());
    assert!(
        io.files.is_empty(),
        "pututline lock error leaked a descriptor"
    );

    // pututxline: the same two error paths.
    io.size_failures = 1;
    assert!(db.utmpx.pututxline(&mut io, &record_x).is_err());
    assert!(
        io.files.is_empty(),
        "pututxline size error leaked a descriptor"
    );
    io.lock_failures = 1;
    assert!(db.utmpx.pututxline(&mut io, &record_x).is_err());
    assert!(
        io.files.is_empty(),
        "pututxline lock error leaked a descriptor"
    );

    // The append helpers: a size error after open must close the descriptor.
    io.size_failures = 1;
    assert!(!db.updwtmp(&mut io, b"/var/log/wtmp", &record));
    assert!(io.files.is_empty(), "append_utmp leaked a descriptor");
    io.size_failures = 1;
    assert!(!db.updwtmpx(&mut io, b"/var/log/wtmpx", &record_x));
    assert!(io.files.is_empty(), "append_utmpx leaked a descriptor");
}

#[test]
fn pututline_locks_before_the_slot_search() {
    let mut io = TestIo::new();
    let mut db = UtmpDb::new();
    let first = user_record(b"ttyv0", *b"t0\0\0", b"alice");
    let updated = user_record(b"ttyv0", *b"t0\0\0", b"bob");
    db.legacy.pututline(&mut io, &first).unwrap();
    io.calls.clear();
    db.legacy.pututline(&mut io, &updated).unwrap();
    assert_eq!(
        io.calls.first().copied(),
        Some("lock"),
        "legacy pututline called {:?}",
        io.calls
    );
    assert!(!io.locked, "pututline left the file locked");

    let first_x = user_record_x(b"ttyv0", *b"t0\0\0", b"alice");
    let updated_x = user_record_x(b"ttyv0", *b"t0\0\0", b"bob");
    db.utmpx.pututxline(&mut io, &first_x).unwrap();
    io.calls.clear();
    db.utmpx.pututxline(&mut io, &updated_x).unwrap();
    assert_eq!(
        io.calls.first().copied(),
        Some("lock"),
        "pututxline called {:?}",
        io.calls
    );
    assert!(!io.locked, "pututxline left the file locked");
}
