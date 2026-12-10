// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for `Platform::posix_fallocate` validation and range reservation.
//!
//! The reserve request is inspected on the wire: the platform must send one
//! `OP_FALLOCATE` request carrying the caller's whole `(offset, len)` range and must never
//! send the exact-size `OP_TRUNCATE`. A recording backend models the server response so the
//! in-range hole and the refused-reservation paths are observable without a real filesystem.

use super::*;
use crate::backend::{FakeSys, Fault};

use core::cell::RefCell;

use raven_abi::types::Rights;
use raven_libc_abi::structs::Timespec;
use raven_libc_sys::sys::EvqEvent;

/// Wire opcode of `OP_FALLOCATE`; kept as a literal so this red test compiles against the
/// tree before the operation exists.
const OP_FALLOCATE: u16 = 24;

fn platform_with_file(data: &[u8]) -> Platform<FakeSys> {
    let fake = FakeSys::new();
    fake.dir(b"/");
    fake.file(b"/f", data);
    Platform::new(fake)
}

#[test]
fn posix_fallocate_rejects_invalid_ranges_before_the_descriptor() {
    let platform = Platform::new(FakeSys::new());
    assert_eq!(platform.posix_fallocate(-1, -1, 10), Err(Errno::EINVAL));
    assert_eq!(platform.posix_fallocate(-1, 0, 0), Err(Errno::EINVAL));
    assert_eq!(platform.posix_fallocate(-1, 0, -1), Err(Errno::EINVAL));
}

#[test]
fn posix_fallocate_reports_range_overflow_as_efbig() {
    let platform = Platform::new(FakeSys::new());
    assert_eq!(
        platform.posix_fallocate(-1, i64::MAX, i64::MAX),
        Err(Errno::EFBIG)
    );
}

#[test]
fn posix_fallocate_rejects_a_bad_descriptor() {
    let platform = Platform::new(FakeSys::new());
    assert_eq!(platform.posix_fallocate(-1, 0, 10), Err(Errno::EBADF));
}

#[test]
fn posix_fallocate_requires_a_writable_descriptor() {
    let platform = platform_with_file(b"data");
    let fd = platform
        .open(b"/f", fcntl::O_RDONLY as u32, 0)
        .expect("open");
    assert_eq!(platform.posix_fallocate(fd, 0, 32), Err(Errno::EBADF));
    assert_eq!(platform.close(fd), Ok(()));
}

#[test]
fn posix_fallocate_on_a_pipe_is_espipe() {
    let platform = Platform::new(FakeSys::new());
    let (reader, _writer) = platform.pipe().expect("pipe");
    assert_eq!(platform.posix_fallocate(reader, 0, 4), Err(Errno::ESPIPE));
}

/// One write or control call observed on the recording backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    Write(Handle),
    Pwrite(Handle),
    Call(Handle, u16),
}

/// A backend that records every server request and answers the reserve/truncate operations
/// from a controllable status. `fstat` can report a stale, smaller size to model a concurrent
/// extension between libc's old stat and truncate calls.
struct Recorded {
    inner: FakeSys,
    calls: RefCell<Vec<Vec<u8>>>,
    events: RefCell<Vec<Event>>,
    reserve_status: i32,
    sync_status: i32,
    reported_size: Option<u64>,
}

impl Recorded {
    fn new(data: &[u8]) -> Self {
        let inner = FakeSys::new();
        inner.dir(b"/");
        inner.file(b"/f", data);
        Self {
            inner,
            calls: RefCell::new(Vec::new()),
            events: RefCell::new(Vec::new()),
            reserve_status: 0,
            sync_status: 0,
            reported_size: None,
        }
    }

    fn last_op(&self) -> Option<u16> {
        let calls = self.calls.borrow();
        calls.last().map(|request| wire_op(request))
    }

    fn reserve_range(&self) -> Option<(u64, u64)> {
        let calls = self.calls.borrow();
        calls
            .iter()
            .rev()
            .find(|request| wire_op(request) == OP_FALLOCATE)
            .map(|request| wire_range(request))
    }

    fn events(&self) -> Vec<Event> {
        self.events.borrow().clone()
    }
}

fn wire_op(request: &[u8]) -> u16 {
    u16::from_le_bytes([request[2], request[3]])
}

fn wire_range(request: &[u8]) -> (u64, u64) {
    let offset = u64::from(u32::from_le_bytes([
        request[8],
        request[9],
        request[10],
        request[11],
    ])) | (u64::from(u32::from_le_bytes([
        request[12],
        request[13],
        request[14],
        request[15],
    ])) << 32);
    let len = u64::from_le_bytes([
        request[16],
        request[17],
        request[18],
        request[19],
        request[20],
        request[21],
        request[22],
        request[23],
    ]);
    (offset, len)
}

impl SysBackend for Recorded {
    fn open(&self, path: &[u8], wire_flags: u32) -> Result<Handle, Errno> {
        self.inner.open(path, wire_flags)
    }

    fn open_mode(&self, path: &[u8], wire_flags: u32, mode: u32) -> Result<Handle, Errno> {
        self.inner.open_mode(path, wire_flags, mode)
    }

    fn umask(&self, mask: u32) -> Result<u32, Errno> {
        self.inner.umask(mask)
    }

    fn read(&self, _handle: Handle, _buf: &mut [u8]) -> Result<usize, Errno> {
        Err(Errno::ENOSYS)
    }

    fn write(&self, handle: Handle, buf: &[u8]) -> Result<usize, Errno> {
        self.events.borrow_mut().push(Event::Write(handle));
        self.inner.write(handle, buf)
    }

    fn pwrite(&self, handle: Handle, buf: &[u8], offset: u64) -> Result<usize, Errno> {
        self.events.borrow_mut().push(Event::Pwrite(handle));
        self.inner.pwrite(handle, buf, offset)
    }

    fn close(&self, handle: Handle) -> Result<(), Errno> {
        self.inner.close(handle)
    }

    fn dup(&self, _handle: Handle, _rights: u32) -> Result<Handle, Errno> {
        Err(Errno::ENOSYS)
    }

    fn fstat(&self, handle: Handle, out: &mut [u8; 64]) -> Result<(), Errno> {
        match self.reported_size {
            Some(size) => WireStat {
                size,
                ..WireStat::default()
            }
            .encode(out)
            .map_err(|error| error.errno()),
            None => self.inner.fstat(handle, out),
        }
    }

    fn call(&self, handle: Handle, req: &[u8], resp: &mut [u8]) -> Result<usize, Errno> {
        self.calls.borrow_mut().push(req.to_vec());
        let op = wire_op(req);
        self.events.borrow_mut().push(Event::Call(handle, op));
        let status = match op {
            OP_FALLOCATE => self.reserve_status,
            raven_proto_fs::OP_TRUNCATE => self.reserve_status,
            raven_proto_fs::OP_SYNC => self.sync_status,
            _ => -i32::from(Errno::ENOENT.0),
        };
        CallResponse::Status(status)
            .encode(resp)
            .map_err(|error| error.errno())
    }

    fn handle_transfer(
        &self,
        _dest: Handle,
        _src: Handle,
        _rights: Rights,
    ) -> Result<Handle, Errno> {
        Err(Errno::ENOSYS)
    }

    fn evq_create(&self) -> Result<Handle, Errno> {
        Err(Errno::ENOSYS)
    }

    fn evq_ctl(
        &self,
        _queue: Handle,
        _op: u32,
        _handle: Handle,
        _events: u32,
        _cookie: u64,
    ) -> Result<(), Errno> {
        Err(Errno::ENOSYS)
    }

    fn evq_wait(
        &self,
        _queue: Handle,
        _out: &mut [EvqEvent],
        _timeout_ns: u64,
    ) -> Result<usize, Errno> {
        Err(Errno::ENOSYS)
    }

    fn map(
        &self,
        _memobj: Handle,
        _offset: usize,
        _addr: usize,
        _len: usize,
        _prot: u32,
        _flags: u32,
    ) -> Result<usize, Errno> {
        Err(Errno::ENOSYS)
    }

    fn unmap(&self, _addr: usize, _len: usize) -> Result<(), Errno> {
        Err(Errno::ENOSYS)
    }

    fn protect(&self, _addr: usize, _len: usize, _prot: u32) -> Result<(), Errno> {
        Err(Errno::ENOSYS)
    }

    fn msync(&self, _addr: usize, _len: usize, _flags: u32) -> Result<(), Errno> {
        Err(Errno::ENOSYS)
    }

    fn memobj_create(&self, _len: usize, _flags: u32) -> Result<Handle, Errno> {
        Err(Errno::ENOSYS)
    }

    fn clock_get(&self, _id: u32) -> Result<Timespec, Errno> {
        Err(Errno::ENOSYS)
    }

    fn nanosleep(&self, _ns: u64) -> Result<(), Errno> {
        Err(Errno::ENOSYS)
    }
}

#[test]
fn posix_fallocate_reserves_without_truncate() {
    // An in-range request still has to reserve the range: the old stat-and-succeed path
    // returned Ok without a server request.
    let in_range = Recorded::new(b"data");
    let platform = Platform::new(in_range);
    let fd = platform.open(b"/f", fcntl::O_RDWR as u32, 0).expect("open");
    assert_eq!(platform.posix_fallocate(fd, 0, 4), Ok(()));
    assert_eq!(platform.backend().last_op(), Some(OP_FALLOCATE));
    assert_eq!(platform.backend().reserve_range(), Some((0, 4)));
    assert_eq!(platform.close(fd), Ok(()));

    // The grow path must send the caller's whole range, never the exact end as a truncate.
    let grow = Recorded::new(b"data");
    let platform = Platform::new(grow);
    let fd = platform.open(b"/f", fcntl::O_RDWR as u32, 0).expect("open");
    assert_eq!(platform.posix_fallocate(fd, 0, 32), Ok(()));
    assert_eq!(platform.backend().last_op(), Some(OP_FALLOCATE));
    assert_eq!(platform.backend().reserve_range(), Some((0, 32)));
    assert_eq!(platform.close(fd), Ok(()));

    // A concurrent extension must not be shrunk: even a stale small fstat must not turn the
    // request into an exact-size OP_TRUNCATE.
    let mut concurrent = Recorded::new(b"data");
    concurrent.reported_size = Some(4);
    let platform = Platform::new(concurrent);
    let fd = platform.open(b"/f", fcntl::O_RDWR as u32, 0).expect("open");
    assert_eq!(platform.posix_fallocate(fd, 4096, 4096), Ok(()));
    assert_eq!(platform.backend().last_op(), Some(OP_FALLOCATE));
    assert_eq!(platform.backend().reserve_range(), Some((4096, 4096)));
    assert_eq!(platform.close(fd), Ok(()));
}

#[test]
fn posix_fallocate_refused_reservation_leaves_the_size() {
    let mut recorded = Recorded::new(b"data");
    recorded.reserve_status = -i32::from(Errno::ENOSPC.0);
    let platform = Platform::new(recorded);
    let fd = platform.open(b"/f", fcntl::O_RDWR as u32, 0).expect("open");
    // In-range: the old path returned Ok without asking the server.
    assert_eq!(platform.posix_fallocate(fd, 0, 4), Err(Errno::ENOSPC));
    assert_eq!(platform.backend().last_op(), Some(OP_FALLOCATE));
    let stat = platform.fstat(fd).expect("fstat");
    assert_eq!(stat.st_size, 4);
    assert_eq!(platform.close(fd), Ok(()));
}

#[test]
fn posix_fallocate_propagates_the_server_unsupported_error() {
    let mut recorded = Recorded::new(b"data");
    recorded.reserve_status = -i32::from(Errno::EOPNOTSUPP.0);
    let platform = Platform::new(recorded);
    let fd = platform.open(b"/f", fcntl::O_RDWR as u32, 0).expect("open");
    assert_eq!(platform.posix_fallocate(fd, 0, 32), Err(Errno::EOPNOTSUPP));
    assert_eq!(platform.backend().last_op(), Some(OP_FALLOCATE));
    assert_eq!(platform.close(fd), Ok(()));
}

#[test]
fn posix_fallocate_still_reports_a_server_call_fault() {
    let platform = platform_with_file(b"data");
    let fd = platform.open(b"/f", fcntl::O_RDWR as u32, 0).expect("open");
    platform.backend().fail_next(Fault::Call, Errno::EIO);
    assert_eq!(platform.posix_fallocate(fd, 0, 32), Err(Errno::EIO));
    assert_eq!(platform.close(fd), Ok(()));
}

#[test]
fn at_calls_follow_the_held_directory_across_rename() {
    // FreeBSD `kern_openat`/`kern_mkdirat`/... namei from the vnode held by the descriptor.
    // Raven keeps the directory name in the OFD; a successful rename must update that held
    // base so every `*at` call still acts inside the directory, not at the saved old name.
    let fake = FakeSys::new();
    fake.dir(b"/");
    fake.dir(b"/work");
    let platform = Platform::new(fake);
    let dir = platform
        .open(b"/work", (fcntl::O_RDONLY | fcntl::O_DIRECTORY) as u32, 0)
        .expect("open directory");
    assert_eq!(platform.rename(b"/work", b"/renamed"), Ok(()));

    // The child exists only under the renamed directory. fchmodat must reach it through the
    // held descriptor; the old saved base `/work` no longer names the directory.
    let child = platform
        .open(
            b"/renamed/child",
            (fcntl::O_CREAT | fcntl::O_RDWR) as u32,
            0o644,
        )
        .expect("create child");
    assert_eq!(platform.close(child), Ok(()));
    assert_eq!(
        crate::compat::fchmodat(&platform, dir, b"child", 0o600, 0),
        Ok(())
    );
    let stat = platform.stat_at(dir, b"child", 0).expect("stat child");
    assert_eq!(stat.st_mode & 0o7777, 0o600);

    // openat must create through the held directory.
    let via_openat = platform
        .openat(
            dir,
            b"via-openat",
            (fcntl::O_CREAT | fcntl::O_RDWR) as u32,
            0o644,
        )
        .expect("openat child");
    assert_eq!(platform.close(via_openat), Ok(()));
    assert!(
        platform.backend().exists(b"/renamed/via-openat"),
        "openat resolved the saved path, not the held directory"
    );
    assert!(!platform.backend().exists(b"/work/via-openat"));

    // mkdirat and symlinkat use the same held-directory base.
    assert_eq!(
        crate::compat::mkdirat(&platform, dir, b"sub", 0o755),
        Ok(())
    );
    assert!(platform.backend().exists(b"/renamed/sub"));
    assert_eq!(
        crate::compat::symlinkat(&platform, b"child", dir, b"link"),
        Ok(())
    );
    assert!(platform.backend().exists(b"/renamed/link"));
    assert_eq!(
        crate::compat::fchownat(&platform, dir, b"child", 1000, 1000, 0),
        Ok(())
    );
    assert_eq!(
        crate::compat::linkat(&platform, dir, b"child", dir, b"hard", 0),
        Ok(())
    );

    // An absolute path ignores the descriptor, including an unusable one.
    let absolute = platform
        .openat(-1, b"/renamed/child", fcntl::O_RDONLY as u32, 0)
        .expect("absolute openat ignores dirfd");
    assert_eq!(platform.close(absolute), Ok(()));
    assert_eq!(
        crate::compat::mkdirat(&platform, -1, b"/absolute", 0o755),
        Ok(())
    );
    assert!(platform.backend().exists(b"/absolute"));
    assert_eq!(
        crate::compat::fchownat(&platform, -1, b"/renamed/child", 0, 0, 0),
        Ok(())
    );
    assert_eq!(
        crate::compat::linkat(
            &platform,
            -1,
            b"/renamed/child",
            -1,
            b"/renamed/hard-absolute",
            0
        ),
        Ok(())
    );

    // FreeBSD `kern_fchmodat` accepts only AT_SYMLINK_NOFOLLOW, and Raven has no lchmod.
    assert_eq!(
        crate::compat::fchmodat(&platform, dir, b"child", 0o644, fcntl::AT_SYMLINK_NOFOLLOW,),
        Err(Errno::EOPNOTSUPP)
    );
    assert_eq!(
        crate::compat::fchmodat(&platform, dir, b"child", 0o644, 0x4000),
        Err(Errno::EINVAL)
    );
    // AT_SYMLINK_FOLLOW is the only linkat flag; NOFOLLOW is not a valid form.
    assert_eq!(
        crate::compat::linkat(
            &platform,
            dir,
            b"child",
            dir,
            b"hard-bad",
            fcntl::AT_SYMLINK_NOFOLLOW,
        ),
        Err(Errno::EINVAL)
    );

    assert_eq!(platform.close(dir), Ok(()));
}

#[test]
fn setfl_append_is_shared_and_writes_at_eof() {
    let platform = platform_with_file(b"data");
    let fd = platform
        .open(b"/f", fcntl::O_WRONLY as u32, 0)
        .expect("open");
    let dup = platform.dup(fd, 0, false).expect("dup");

    assert_eq!(
        platform.fcntl(fd, fcntl::F_SETFL, i64::from(fcntl::O_APPEND)),
        Ok(0)
    );
    let flags = platform.fcntl(dup, fcntl::F_GETFL, 0).expect("getfl");
    assert_eq!(
        flags as u32 & fcntl::O_APPEND as u32,
        fcntl::O_APPEND as u32
    );

    // The shared description writes at the provider's current EOF.
    assert_eq!(platform.write(fd, b"x"), Ok(1));
    let reader = platform
        .open(b"/f", fcntl::O_RDONLY as u32, 0)
        .expect("read open");
    let mut buffer = [0u8; 8];
    let read = platform.read(reader, &mut buffer).expect("read");
    assert_eq!(&buffer[..read], b"datax");

    // A positioned write still uses its explicit offset.
    assert_eq!(platform.pwrite(fd, b"Z", 0), Ok(1));
    let mut positioned = [0u8; 8];
    let read = platform.pread(reader, &mut positioned, 0).expect("pread");
    assert_eq!(&positioned[..read], b"Zatax");

    assert_eq!(platform.close(reader), Ok(()));
    assert_eq!(platform.close(dup), Ok(()));
    assert_eq!(platform.close(fd), Ok(()));
}

#[test]
fn sync_write_requests_provider_flush() {
    use raven_libc_abi::fcntl::{O_DSYNC, O_SYNC, O_WRONLY};

    // FreeBSD `get_write_ioflag`: O_SYNC makes the write request file-integrity
    // completion, and the provider's completion error is the write result.
    let platform = Platform::new(Recorded::new(b""));
    let fd = platform
        .open(b"/f", (O_WRONLY | O_SYNC) as u32, 0)
        .expect("open O_SYNC");
    let handle = platform.get(fd).expect("fd").handle();
    let base = platform.backend().events().len();
    assert_eq!(platform.write(fd, b"abc"), Ok(3));
    assert_eq!(
        platform.backend().events()[base..],
        [
            Event::Write(handle),
            Event::Call(handle, raven_proto_fs::OP_SYNC)
        ]
    );
    assert_eq!(
        platform.backend().inner.contents(b"/f"),
        Some(b"abc".to_vec())
    );
    assert_eq!(platform.close(fd), Ok(()));

    // O_DSYNC requests the data-integrity completion as a subset of the same guarantee.
    let platform = Platform::new(Recorded::new(b""));
    let fd = platform
        .open(b"/f", (O_WRONLY | O_DSYNC) as u32, 0)
        .expect("open O_DSYNC");
    let handle = platform.get(fd).expect("fd").handle();
    let base = platform.backend().events().len();
    assert_eq!(platform.write(fd, b"def"), Ok(3));
    assert_eq!(
        platform.backend().events()[base..],
        [
            Event::Write(handle),
            Event::Call(handle, raven_proto_fs::OP_SYNC)
        ]
    );
    assert_eq!(
        platform.backend().inner.contents(b"/f"),
        Some(b"def".to_vec())
    );
    assert_eq!(platform.close(fd), Ok(()));

    // An unflagged write must not claim a synchronized completion.
    let platform = Platform::new(Recorded::new(b""));
    let fd = platform
        .open(b"/f", O_WRONLY as u32, 0)
        .expect("open plain");
    let handle = platform.get(fd).expect("fd").handle();
    let base = platform.backend().events().len();
    assert_eq!(platform.write(fd, b"ghi"), Ok(3));
    assert_eq!(platform.backend().events()[base..], [Event::Write(handle)]);
    assert_eq!(platform.close(fd), Ok(()));

    // A completion failure is returned, never hidden as a successful write.
    let mut failing = Recorded::new(b"");
    failing.sync_status = -i32::from(Errno::EIO.0);
    let platform = Platform::new(failing);
    let fd = platform
        .open(b"/f", (O_WRONLY | O_SYNC) as u32, 0)
        .expect("open O_SYNC");
    assert_eq!(platform.write(fd, b"xyz"), Err(Errno::EIO));
    assert_eq!(platform.close(fd), Ok(()));

    // pwrite uses the same donor write path with an explicit offset.
    let platform = Platform::new(Recorded::new(b""));
    let fd = platform
        .open(b"/f", (O_WRONLY | O_SYNC) as u32, 0)
        .expect("open O_SYNC");
    let handle = platform.get(fd).expect("fd").handle();
    let base = platform.backend().events().len();
    assert_eq!(platform.pwrite(fd, b"j", 0), Ok(1));
    assert_eq!(
        platform.backend().events()[base..],
        [
            Event::Pwrite(handle),
            Event::Call(handle, raven_proto_fs::OP_SYNC)
        ]
    );
    assert_eq!(platform.close(fd), Ok(()));

    // `_SC_SYNCHRONIZED_IO` is advertised only because the completion is implemented.
    let advertised = crate::conf::sysconf(
        raven_libc_abi::sysconf::_SC_SYNCHRONIZED_IO,
        &crate::conf::SysconfInputs::default(),
    )
    .expect("_SC_SYNCHRONIZED_IO");
    assert!(advertised > 0);
}

#[test]
fn access_checks_requested_rights() {
    // FreeBSD `kern_accessat`/`vn_access`/`vaccess`: select the owner, group or other class for
    // the caller actually making the check, and require every requested bit in that class.
    let fake = FakeSys::new();
    fake.dir(b"/");
    fake.node(b"/f640", b"", 0o100_640, OfdKind::File);
    fake.node(b"/f100", b"", 0o100_100, OfdKind::File);
    fake.node(b"/f755", b"", 0o100_755, OfdKind::File);
    fake.node(b"/f000", b"", 0o100_000, OfdKind::File);
    let platform = Platform::new(fake);

    // FakeSys nodes are owned by uid/gid 1000. The other class and the effective root set
    // therefore select different bits for the same file.
    let owner = AccessCredentials::from_slice(1000, 1000, &[]);
    let other = AccessCredentials::from_slice(2000, 2000, &[]);
    let root = AccessCredentials::from_slice(0, 0, &[]);
    assert_eq!(
        platform.access_with_credentials(b"/f640", fcntl::R_OK, other, false),
        Err(Errno::EACCES)
    );
    assert_eq!(
        platform.access_with_credentials(b"/f640", fcntl::W_OK, other, false),
        Err(Errno::EACCES)
    );
    assert_eq!(
        platform.access_with_credentials(b"/f640", fcntl::R_OK, owner, false),
        Ok(())
    );
    assert_eq!(
        platform.access_with_credentials(b"/f640", fcntl::W_OK, owner, false),
        Ok(())
    );
    assert_eq!(
        platform.access_with_credentials(b"/f640", fcntl::R_OK, root, false),
        Ok(())
    );
    assert_eq!(
        platform.access_with_credentials(b"/f640", fcntl::W_OK, root, false),
        Ok(())
    );

    // The group class is selected by the file gid, including supplementary membership.
    let group = AccessCredentials::from_slice(2000, 1000, &[]);
    assert_eq!(
        platform.access_with_credentials(b"/f640", fcntl::R_OK, group, false),
        Ok(())
    );
    assert_eq!(
        platform.access_with_credentials(b"/f640", fcntl::W_OK, group, false),
        Err(Errno::EACCES)
    );
    let supplementary = AccessCredentials::from_slice(2000, 2000, &[1000]);
    assert_eq!(
        platform.access_with_credentials(b"/f640", fcntl::R_OK, supplementary, false),
        Ok(())
    );

    // X_OK is not "any execute bit": the owner bit on f100 does not grant the other class.
    assert_eq!(
        platform.access_with_credentials(b"/f100", fcntl::X_OK, other, false),
        Err(Errno::EACCES)
    );
    assert_eq!(
        platform.access_with_credentials(b"/f100", fcntl::X_OK, owner, false),
        Ok(())
    );
    assert_eq!(
        platform.access_with_credentials(b"/f100", fcntl::X_OK, root, false),
        Ok(())
    );
    assert_eq!(
        platform.access_with_credentials(b"/f755", fcntl::X_OK, other, false),
        Ok(())
    );

    // Every requested bit must be present; F_OK only requires the path to exist.
    assert_eq!(
        platform.access_with_credentials(b"/f640", fcntl::R_OK | fcntl::W_OK, other, false),
        Err(Errno::EACCES)
    );
    assert_eq!(
        platform.access_with_credentials(b"/f640", fcntl::R_OK | fcntl::W_OK, owner, false),
        Ok(())
    );
    assert_eq!(
        platform.access_with_credentials(b"/f640", 0, other, false),
        Ok(())
    );
    assert_eq!(
        platform.access_with_credentials(b"/missing", 0, other, false),
        Err(Errno::ENOENT)
    );

    // Unsupported request bits are rejected before the path is consulted.
    assert_eq!(
        platform.access_with_credentials(b"/f000", 0o10, other, false),
        Err(Errno::EINVAL)
    );
}

#[test]
fn socket_handle_lookup_tracks_install_attach_dup_and_close() {
    let fake = FakeSys::new();
    fake.file(b"/s", b"");
    let handle = fake.open(b"file:/s", 3).expect("handle");
    let attached = fake.open(b"file:/s", 3).expect("second handle");
    let platform = Platform::new(fake);
    let fd = platform
        .install(handle, OfdKind::Socket, 2, None, false)
        .expect("socket");
    assert_eq!(platform.fd_for_socket_handle(handle), Some(fd));

    // A pending socket has no handle until `attach_handle`.
    let pending = platform
        .install_pending(OfdKind::Socket, 2, None, false)
        .expect("pending");
    assert_eq!(platform.fd_for_socket_handle(attached), None);
    let index = platform.get(pending).expect("pending ref").index();
    platform.attach_handle(index, attached).expect("attach");
    assert_eq!(platform.fd_for_socket_handle(attached), Some(pending));

    // `dup` keeps the handle reachable; closing one fd leaves the other.
    let duplicate = platform.dup(fd, 0, false).expect("dup");
    assert!(matches!(
        platform.fd_for_socket_handle(handle),
        Some(value) if value == fd || value == duplicate
    ));
    platform.close(duplicate).expect("close duplicate");
    assert_eq!(platform.fd_for_socket_handle(handle), Some(fd));

    // The last descriptor detaches the handle.
    platform.close(fd).expect("close");
    assert_eq!(platform.fd_for_socket_handle(handle), None);
    platform.close(pending).expect("close pending");
    assert_eq!(platform.fd_for_socket_handle(attached), None);
}

#[test]
fn fork_child_owns_one_reference_per_inherited_ofd() {
    let fake = FakeSys::new();
    fake.dir(b"/");
    fake.file(b"/a", b"x");
    let platform = Platform::new(fake);

    // The kernel copies the parent handle table into the child: an inherited pipe/socket OFD
    // carries one handle slot. Model that inherited slot and a second, unrelated inherited file
    // so a leaked reference is visible after the child closes the visible descriptor.
    let file = platform
        .open(b"/a", fcntl::O_RDONLY as u32, 0)
        .expect("file");
    let file_handle = platform.get(file).expect("file").handle();
    let inherited_pipe = platform
        .backend()
        .dup(file_handle, Rights::ALL.bits())
        .expect("inherited pipe handle");
    let pipe = platform
        .install(
            inherited_pipe,
            OfdKind::Pipe,
            fcntl::O_RDONLY as u32,
            None,
            false,
        )
        .expect("pipe");
    let pipe_index = platform.get(pipe).expect("pipe").index();
    let inherited_socket = platform
        .backend()
        .dup(file_handle, Rights::ALL.bits())
        .expect("inherited socket handle");
    let socket = platform
        .install(inherited_socket, OfdKind::Socket, 2, None, false)
        .expect("socket");
    let socket_index = platform.get(socket).expect("socket").index();
    let before_fork = platform.backend().open_handles();

    platform.fork_child_inherit();

    let child_pipe = platform.get(pipe).expect("pipe").handle();
    let child_socket = platform.get(socket).expect("socket").handle();
    assert_ne!(
        child_pipe, inherited_pipe,
        "the child takes a fresh scheme handle for the pipe"
    );
    assert_ne!(
        child_socket, inherited_socket,
        "the child takes a fresh scheme handle for the socket"
    );
    assert_eq!(
        platform.ofd_handle(pipe_index),
        Some(child_pipe),
        "the OFD is the authority for the live pipe handle"
    );
    assert_eq!(
        platform.ofd_handle(socket_index),
        Some(child_socket),
        "the OFD is the authority for the live socket handle"
    );
    assert_eq!(
        platform.fd_for_socket_handle(inherited_socket),
        None,
        "the inherited socket handle is no longer indexed"
    );
    assert_eq!(
        platform.fd_for_socket_handle(child_socket),
        Some(socket),
        "the fresh socket handle resolves to the inherited descriptor"
    );
    let mut byte = [0u8; 1];
    for (inherited, what) in [(inherited_pipe, "pipe"), (inherited_socket, "socket")] {
        assert_eq!(
            platform.backend().read(inherited, &mut byte),
            Err(Errno::EBADF),
            "the inherited {what} slot is released at fork, not kept until child exit"
        );
    }
    assert_eq!(
        platform.backend().open_handles(),
        before_fork,
        "each DUP replaces its inherited reference one-for-one"
    );

    // Closing the visible descriptors releases the one child reference each. A second reference
    // would keep a writer alive past the close and the parent reader could miss EOF.
    platform.close(pipe).expect("child pipe close");
    platform.close(socket).expect("child socket close");
    assert_eq!(
        platform.backend().open_handles(),
        before_fork - 2,
        "no pipe/socket reference is leaked past the child's close"
    );
    platform.close(file).expect("file close");
    assert_eq!(platform.backend().open_handles(), before_fork - 3);
}
