// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The file-backed POSIX message-queue object.
//!
//! Raven has no kernel mqueue primitive. POSIX leaves the object representation
//! implementation-defined, so a queue is one file in the ramfs `/tmp` mount (`/tmp/mq-<name>`)
//! with a fixed header and `mq_maxmsg` fixed slots. The header carries the geometry, the current
//! message count and the next insertion sequence; a slot carries `(sequence, priority, length)`
//! and the payload. A whole-file advisory record lock serialises processes, and a process-local
//! lock serialises threads (record locks are per process). Blocking is a bounded re-check of the
//! same record-lock protocol, because the kernel has no sleep/wake object shared by name.
//!
//! Donor: FreeBSD `sys/kern/uipc_mqueue.c` (`kern_kmq_open`, `mqueue_send`/`_mqueue_send`,
//! `mqueue_receive`/`_mqueue_recv`, `kern_kmq_setattr`, `sys_kmq_unlink`), BSD-2-Clause. The
//! donor's list insertion order (higher priority first, FIFO within a priority) and its error
//! set are preserved; the storage and wake mechanism are Raven's file and record-lock
//! primitives.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_abi::types::clock;
use raven_libc_abi::errno::Errno as LibcErrno;
use raven_libc_abi::fcntl::{
    F_SETLK, F_SETLKW, F_UNLCK, F_WRLCK, O_ACCMODE, O_CLOEXEC, O_CREAT, O_EXCL, O_NONBLOCK,
    O_RDONLY, O_RDWR, O_WRONLY,
};
use raven_libc_abi::structs::{Flock, Timespec};
use raven_libc_ipc::mqueue;
use raven_libc_platform::fcntl::record_lock;
use raven_libc_platform::{Lock, Platform, SysBackend};

/// The directory prefix of a queue path.
const PREFIX: &[u8] = b"/tmp/mq-";

/// The fixed header size.
const HEADER_LEN: usize = 64;

/// One slot header: sequence, priority, length and reserved padding.
const SLOT_HEADER: usize = 16;

/// Header magic (`MQ01` in little endian).
const MAGIC: u32 = u32::from_le_bytes(*b"MQ01");

/// On-disk format version.
const VERSION: u16 = 1;

/// The re-check interval for a blocking send/receive.
const WAIT_NS: u64 = 1_000_000;

/// The decoded queue header.
#[derive(Clone, Copy)]
struct Header {
    maxmsg: u32,
    msgsize: u32,
    curmsgs: u32,
    next_seq: u64,
    total_bytes: u64,
}

/// A `struct mq_attr` in the C `long` fields the shell reads and writes.
#[derive(Clone, Copy, Default)]
pub(crate) struct Attr {
    pub(crate) flags: i64,
    pub(crate) maxmsg: i64,
    pub(crate) msgsize: i64,
    pub(crate) curmsgs: i64,
}

impl Attr {
    /// Build the attribute from the eight C words (the four reserved words are ignored).
    pub(crate) fn from_words(words: [i64; 8]) -> Self {
        Self {
            flags: words[0],
            maxmsg: words[1],
            msgsize: words[2],
            curmsgs: words[3],
        }
    }

    /// The eight C words, with the reserved words zeroed.
    pub(crate) fn to_words(self) -> [i64; 8] {
        [
            self.flags,
            self.maxmsg,
            self.msgsize,
            self.curmsgs,
            0,
            0,
            0,
            0,
        ]
    }
}

/// A process-local spin lock for one queue.
struct ProcessLock {
    held: AtomicBool,
}

impl ProcessLock {
    const fn new() -> Self {
        Self {
            held: AtomicBool::new(false),
        }
    }

    fn acquire(&self) -> ProcessGuard<'_> {
        while self.held.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        ProcessGuard { lock: self }
    }
}

/// Releases the process-local queue lock on every return path.
struct ProcessGuard<'a> {
    lock: &'a ProcessLock,
}

impl Drop for ProcessGuard<'_> {
    fn drop(&mut self) {
        self.lock.held.store(false, Ordering::Release);
    }
}

/// One open message-queue description.
pub(crate) struct Queue {
    fd: i32,
    handle: Handle,
    access: i32,
    nonblock: AtomicBool,
    maxmsg: u32,
    msgsize: u32,
    lock: ProcessLock,
}

impl Queue {
    pub(crate) fn maxmsg(&self) -> u32 {
        self.maxmsg
    }

    pub(crate) fn msgsize(&self) -> i64 {
        i64::from(self.msgsize)
    }

    pub(crate) fn access(&self) -> i32 {
        self.access
    }

    pub(crate) fn nonblock(&self) -> bool {
        self.nonblock.load(Ordering::Acquire)
    }

    /// Check that `fd` still names this queue's open file description.
    pub(crate) fn matches<B: SysBackend, L: Lock>(
        &self,
        platform: &Platform<B, L>,
        fd: i32,
    ) -> Result<(), Errno> {
        let reference = platform.get(fd)?;
        if reference.handle() == self.handle {
            Ok(())
        } else {
            Err(Errno::EBADF)
        }
    }
}

/// The process-local table of open queues keyed by the public `mqd_t`.
#[derive(Default)]
pub(crate) struct Registry {
    queues: BTreeMap<i32, Arc<Queue>>,
}

impl Registry {
    pub(crate) fn insert(&mut self, queue: Arc<Queue>) -> Option<Arc<Queue>> {
        self.queues.insert(queue.fd, queue)
    }

    pub(crate) fn get(&self, fd: i32) -> Option<Arc<Queue>> {
        self.queues.get(&fd).cloned()
    }

    pub(crate) fn remove(&mut self, fd: i32) -> Option<Arc<Queue>> {
        self.queues.remove(&fd)
    }
}

/// Holds the whole-file write lock and unlocks it on every return path.
struct FileGuard<'a, B: SysBackend, L: Lock> {
    platform: &'a Platform<B, L>,
    fd: i32,
}

impl<'a, B: SysBackend, L: Lock> FileGuard<'a, B, L> {
    fn acquire(platform: &'a Platform<B, L>, fd: i32) -> Result<Self, Errno> {
        let mut lock = Flock {
            l_type: i16::try_from(F_WRLCK).unwrap_or(0),
            l_whence: 0,
            l_start: 0,
            l_len: 0,
            l_pid: 0,
        };
        record_lock(platform, fd, F_SETLKW, &mut lock)?;
        Ok(Self { platform, fd })
    }
}

impl<B: SysBackend, L: Lock> Drop for FileGuard<'_, B, L> {
    fn drop(&mut self) {
        let mut lock = Flock {
            l_type: i16::try_from(F_UNLCK).unwrap_or(0),
            l_whence: 0,
            l_start: 0,
            l_len: 0,
            l_pid: 0,
        };
        let _ = record_lock(self.platform, self.fd, F_SETLK, &mut lock);
    }
}

/// Convert a C-library error into the platform error domain.
fn abi(error: LibcErrno) -> Errno {
    Errno(error.0)
}

/// The `/tmp` path of a queue name.
fn path(name: &[u8]) -> Result<Vec<u8>, LibcErrno> {
    mqueue::validate_name(name)?;
    let Some(rest) = name.strip_prefix(b"/") else {
        return Err(LibcErrno(raven_libc_abi::errno::EINVAL as u16));
    };
    let mut out = Vec::with_capacity(PREFIX.len().saturating_add(rest.len()));
    out.extend_from_slice(PREFIX);
    out.extend_from_slice(rest);
    Ok(out)
}

fn get_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let part = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([part[0], part[1]]))
}

fn get_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let part = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([part[0], part[1], part[2], part[3]]))
}

fn get_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let part = bytes.get(offset..offset.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        part[0], part[1], part[2], part[3], part[4], part[5], part[6], part[7],
    ]))
}

fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
    let end = offset.saturating_add(2);
    if let Some(part) = bytes.get_mut(offset..end) {
        part.copy_from_slice(&value.to_le_bytes());
    }
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    let end = offset.saturating_add(4);
    if let Some(part) = bytes.get_mut(offset..end) {
        part.copy_from_slice(&value.to_le_bytes());
    }
}

fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
    let end = offset.saturating_add(8);
    if let Some(part) = bytes.get_mut(offset..end) {
        part.copy_from_slice(&value.to_le_bytes());
    }
}

fn slot_size(msgsize: u32) -> Option<usize> {
    usize::try_from(msgsize).ok()?.checked_add(SLOT_HEADER)
}

fn slot_offset(index: u32, msgsize: u32) -> Option<i64> {
    let size = slot_size(msgsize)?;
    let offset = HEADER_LEN.checked_add(usize::try_from(index).ok()?.checked_mul(size)?)?;
    i64::try_from(offset).ok()
}

impl Header {
    fn encode(self) -> [u8; HEADER_LEN] {
        let mut raw = [0u8; HEADER_LEN];
        put_u32(&mut raw, 0, MAGIC);
        put_u16(&mut raw, 4, VERSION);
        put_u32(&mut raw, 8, self.maxmsg);
        put_u32(&mut raw, 12, self.msgsize);
        put_u32(&mut raw, 16, self.curmsgs);
        put_u64(&mut raw, 24, self.next_seq);
        put_u64(&mut raw, 32, self.total_bytes);
        raw
    }

    fn decode(raw: &[u8]) -> Option<Self> {
        if get_u32(raw, 0)? != MAGIC || get_u16(raw, 4)? != VERSION {
            return None;
        }
        let maxmsg = get_u32(raw, 8)?;
        let msgsize = get_u32(raw, 12)?;
        let curmsgs = get_u32(raw, 16)?;
        if maxmsg == 0
            || i64::from(maxmsg) > mqueue::MQ_MAXMSG
            || msgsize == 0
            || i64::from(msgsize) > mqueue::MQ_MSGSIZE
            || curmsgs > maxmsg
        {
            return None;
        }
        Some(Self {
            maxmsg,
            msgsize,
            curmsgs,
            next_seq: get_u64(raw, 24)?,
            total_bytes: get_u64(raw, 32)?,
        })
    }
}

fn read_at<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    buffer: &mut [u8],
    offset: i64,
) -> Result<(), Errno> {
    let mut done = 0usize;
    while done < buffer.len() {
        let at = offset.saturating_add(i64::try_from(done).unwrap_or(i64::MAX));
        let Some(rest) = buffer.get_mut(done..) else {
            return Err(Errno::EIO);
        };
        let count = platform.pread(fd, rest, at)?;
        if count == 0 {
            return Err(Errno::EIO);
        }
        done = done.saturating_add(count.min(rest.len()));
    }
    Ok(())
}

fn write_at<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    buffer: &[u8],
    offset: i64,
) -> Result<(), Errno> {
    let mut done = 0usize;
    while done < buffer.len() {
        let at = offset.saturating_add(i64::try_from(done).unwrap_or(i64::MAX));
        let Some(rest) = buffer.get(done..) else {
            return Err(Errno::EIO);
        };
        let count = platform.pwrite(fd, rest, at)?;
        if count == 0 {
            return Err(Errno::EIO);
        }
        done = done.saturating_add(count.min(rest.len()));
    }
    Ok(())
}

/// Read one slot header, treating a slot that starts beyond the file's end as unused.
fn read_slot<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    offset: i64,
) -> Result<Option<[u8; SLOT_HEADER]>, Errno> {
    let mut raw = [0u8; SLOT_HEADER];
    let mut done = 0usize;
    while done < raw.len() {
        let Some(rest) = raw.get_mut(done..) else {
            return Err(Errno::EIO);
        };
        let at = offset.saturating_add(i64::try_from(done).unwrap_or(i64::MAX));
        let count = platform.pread(fd, rest, at)?;
        if count == 0 {
            if done == 0 {
                return Ok(None);
            }
            return Err(Errno::EIO);
        }
        done = done.saturating_add(count.min(rest.len()));
    }
    Ok(Some(raw))
}

fn read_header<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
) -> Result<Header, Errno> {
    let mut raw = [0u8; HEADER_LEN];
    read_at(platform, fd, &mut raw, 0)?;
    Header::decode(&raw).ok_or(Errno::EIO)
}

fn write_header<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    header: Header,
) -> Result<(), Errno> {
    let raw = header.encode();
    write_at(platform, fd, &raw, 0)
}

/// Open or create one queue and return its `mqd_t` plus the description.
pub(crate) fn open<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    name: &[u8],
    flags: i32,
    mode: u32,
    attr: Option<Attr>,
) -> Result<(i32, Arc<Queue>), Errno> {
    if flags & O_ACCMODE == O_ACCMODE || flags & raven_libc_abi::fcntl::O_EXEC != 0 {
        return Err(Errno::EINVAL);
    }
    if flags & O_CREAT != 0 {
        if let Some(attr) = attr {
            mqueue::validate_create_attr(attr.maxmsg, attr.msgsize).map_err(abi)?;
        }
    }
    let path = path(name).map_err(abi)?;
    let access = flags & O_ACCMODE;
    let wire = (O_RDWR | O_CLOEXEC) as u32;

    let (fd, created) = if flags & O_CREAT != 0 {
        let create = (O_RDWR | O_CREAT | O_EXCL | O_CLOEXEC) as u32;
        match platform.open(&path, create, mode) {
            Ok(fd) => (fd, true),
            Err(Errno::EEXIST) if flags & O_EXCL != 0 => return Err(Errno::EEXIST),
            Err(Errno::EEXIST) => {
                let fd = platform.open(&path, wire, 0)?;
                (fd, false)
            }
            Err(error) => return Err(error),
        }
    } else {
        let fd = platform.open(&path, wire, 0)?;
        (fd, false)
    };

    let header_result = (|| {
        let _file = FileGuard::acquire(platform, fd)?;
        if created {
            let maxmsg = attr.map_or(mqueue::DEFAULT_MAXMSG, |attr| attr.maxmsg);
            let msgsize = attr.map_or(mqueue::DEFAULT_MSGSIZE, |attr| attr.msgsize);
            let header = Header {
                maxmsg: u32::try_from(maxmsg).map_err(|_| Errno::EINVAL)?,
                msgsize: u32::try_from(msgsize).map_err(|_| Errno::EINVAL)?,
                curmsgs: 0,
                next_seq: 1,
                total_bytes: 0,
            };
            write_header(platform, fd, header)?;
            Ok(header)
        } else {
            read_header(platform, fd)
        }
    })();

    let header = match header_result {
        Ok(header) => header,
        Err(error) => {
            let _ = platform.close(fd);
            if created {
                let _ = platform.unlink(&path);
            }
            return Err(error);
        }
    };
    let reference = match platform.get(fd) {
        Ok(reference) => reference,
        Err(error) => {
            let _ = platform.close(fd);
            return Err(error);
        }
    };
    let handle = reference.handle();
    drop(reference);
    let queue = Arc::new(Queue {
        fd,
        handle,
        access,
        nonblock: AtomicBool::new(flags & O_NONBLOCK != 0),
        maxmsg: header.maxmsg,
        msgsize: header.msgsize,
        lock: ProcessLock::new(),
    });
    Ok((fd, queue))
}

/// `mq_close`: close one public descriptor after the registry has dropped it.
pub(crate) fn close<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    queue: &Queue,
) -> Result<(), Errno> {
    let _process = queue.lock.acquire();
    platform.close(queue.fd)
}

/// `mq_unlink`: remove the name. Open descriptors keep their file and state.
pub(crate) fn unlink<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    name: &[u8],
) -> Result<(), Errno> {
    let path = path(name).map_err(abi)?;
    platform.unlink(&path)
}

fn deadline_valid(timeout: &Timespec) -> Result<(), Errno> {
    if timeout.tv_nsec < 0 || timeout.tv_nsec >= 1_000_000_000 {
        Err(Errno::EINVAL)
    } else {
        Ok(())
    }
}

/// Remaining nanoseconds before an absolute realtime deadline.
fn remaining_ns<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    timeout: &Timespec,
) -> Result<Option<u64>, Errno> {
    let now = platform.backend().clock_get(clock::REALTIME)?;
    let sec = i128::from(timeout.tv_sec) - i128::from(now.tv_sec);
    let nsec = i128::from(timeout.tv_nsec) - i128::from(now.tv_nsec);
    let total = sec
        .checked_mul(1_000_000_000)
        .and_then(|value| value.checked_add(nsec))
        .ok_or(Errno::EINVAL)?;
    if total <= 0 {
        return Ok(None);
    }
    Ok(Some(u64::try_from(total).unwrap_or(u64::MAX)))
}

fn wait_step<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    timeout: Option<&Timespec>,
) -> Result<(), Errno> {
    let sleep = match timeout {
        None => WAIT_NS,
        Some(timeout) => match remaining_ns(platform, timeout)? {
            None => return Err(Errno::ETIMEDOUT),
            Some(remaining) => remaining.min(WAIT_NS),
        },
    };
    platform.backend().nanosleep(sleep)
}

/// `mq_send`/`mq_timedsend`.
pub(crate) fn send<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    queue: &Queue,
    message: &[u8],
    priority: u32,
    timeout: Option<&Timespec>,
) -> Result<(), Errno> {
    mqueue::validate_send(priority, message.len(), queue.msgsize()).map_err(abi)?;
    if queue.access & O_ACCMODE == O_RDONLY {
        return Err(Errno::EBADF);
    }
    let mut checked = false;
    loop {
        {
            let _process = queue.lock.acquire();
            let _file = FileGuard::acquire(platform, queue.fd)?;
            let mut header = read_header(platform, queue.fd)?;
            if header.curmsgs < header.maxmsg {
                insert(platform, queue.fd, &mut header, message, priority)?;
                write_header(platform, queue.fd, header)?;
                return Ok(());
            }
        }
        if queue.nonblock() {
            return Err(Errno::EAGAIN);
        }
        if let Some(timeout) = timeout
            && !checked
        {
            deadline_valid(timeout)?;
            checked = true;
        }
        wait_step(platform, timeout)?;
    }
}

fn insert<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    header: &mut Header,
    message: &[u8],
    priority: u32,
) -> Result<(), Errno> {
    let mut free = None;
    for index in 0..header.maxmsg {
        let offset = slot_offset(index, header.msgsize).ok_or(Errno::EIO)?;
        let raw = read_slot(platform, fd, offset)?;
        let used = raw.and_then(|raw| get_u64(&raw, 0)).unwrap_or(0);
        if used == 0 {
            free = Some(offset);
            break;
        }
    }
    let offset = free.ok_or(Errno::EIO)?;
    let length = u16::try_from(message.len()).map_err(|_| Errno::EMSGSIZE)?;
    let sequence = header.next_seq;
    header.next_seq = if sequence == u64::MAX {
        1
    } else {
        sequence + 1
    };
    header.curmsgs = header.curmsgs.saturating_add(1);
    header.total_bytes = header
        .total_bytes
        .saturating_add(u64::try_from(message.len()).unwrap_or(u64::MAX));
    let payload = offset.saturating_add(i64::try_from(SLOT_HEADER).unwrap_or(i64::MAX));
    write_at(platform, fd, message, payload)?;
    let mut raw = [0u8; SLOT_HEADER];
    put_u64(&mut raw, 0, sequence);
    put_u16(&mut raw, 8, u16::try_from(priority).unwrap_or(u16::MAX));
    put_u16(&mut raw, 10, length);
    write_at(platform, fd, &raw, offset)
}

/// `mq_receive`/`mq_timedreceive`; returns `(length, priority)`.
pub(crate) fn receive<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    queue: &Queue,
    buffer: &mut [u8],
    timeout: Option<&Timespec>,
) -> Result<(usize, u32), Errno> {
    mqueue::validate_receive_length(buffer.len(), queue.msgsize()).map_err(abi)?;
    if queue.access & O_ACCMODE == O_WRONLY {
        return Err(Errno::EBADF);
    }
    let mut checked = false;
    loop {
        {
            let _process = queue.lock.acquire();
            let _file = FileGuard::acquire(platform, queue.fd)?;
            let mut header = read_header(platform, queue.fd)?;
            if let Some(result) = take(platform, queue.fd, &mut header, buffer)? {
                write_header(platform, queue.fd, header)?;
                return Ok(result);
            }
        }
        if queue.nonblock() {
            return Err(Errno::EAGAIN);
        }
        if let Some(timeout) = timeout
            && !checked
        {
            deadline_valid(timeout)?;
            checked = true;
        }
        wait_step(platform, timeout)?;
    }
}

fn take<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    header: &mut Header,
    buffer: &mut [u8],
) -> Result<Option<(usize, u32)>, Errno> {
    let mut best: Option<(i64, u16, u16, u64)> = None;
    for index in 0..header.maxmsg {
        let offset = slot_offset(index, header.msgsize).ok_or(Errno::EIO)?;
        let Some(raw) = read_slot(platform, fd, offset)? else {
            continue;
        };
        let sequence = get_u64(&raw, 0).ok_or(Errno::EIO)?;
        if sequence == 0 {
            continue;
        }
        let priority = get_u16(&raw, 8).ok_or(Errno::EIO)?;
        let length = get_u16(&raw, 10).ok_or(Errno::EIO)?;
        if u32::from(length) > header.msgsize {
            return Err(Errno::EIO);
        }
        let replace = match best {
            None => true,
            Some((_, best_priority, _, best_sequence)) => {
                priority > best_priority || (priority == best_priority && sequence < best_sequence)
            }
        };
        if replace {
            best = Some((offset, priority, length, sequence));
        }
    }
    let Some((offset, priority, length, _)) = best else {
        return Ok(None);
    };
    let length_usize = usize::from(length);
    let Some(destination) = buffer.get_mut(..length_usize) else {
        return Err(Errno::EMSGSIZE);
    };
    let payload = offset.saturating_add(i64::try_from(SLOT_HEADER).unwrap_or(i64::MAX));
    read_at(platform, fd, destination, payload)?;
    let raw = [0u8; SLOT_HEADER];
    write_at(platform, fd, &raw, offset)?;
    header.curmsgs = header.curmsgs.saturating_sub(1);
    header.total_bytes = header
        .total_bytes
        .saturating_sub(u64::try_from(length_usize).unwrap_or(u64::MAX));
    Ok(Some((length_usize, u32::from(priority))))
}

/// `mq_getattr`.
pub(crate) fn getattr<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    queue: &Queue,
) -> Result<Attr, Errno> {
    let _process = queue.lock.acquire();
    let _file = FileGuard::acquire(platform, queue.fd)?;
    let header = read_header(platform, queue.fd)?;
    Ok(Attr {
        flags: if queue.nonblock() {
            i64::from(O_NONBLOCK)
        } else {
            0
        },
        maxmsg: i64::from(header.maxmsg),
        msgsize: i64::from(header.msgsize),
        curmsgs: i64::from(header.curmsgs),
    })
}

/// `mq_setattr`; returns the previous attribute.
pub(crate) fn setattr<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    queue: &Queue,
    attr: Option<Attr>,
) -> Result<Attr, Errno> {
    if let Some(attr) = attr {
        mqueue::validate_flags(attr.flags).map_err(abi)?;
    }
    let _process = queue.lock.acquire();
    let _file = FileGuard::acquire(platform, queue.fd)?;
    let header = read_header(platform, queue.fd)?;
    let old = Attr {
        flags: if queue.nonblock() {
            i64::from(O_NONBLOCK)
        } else {
            0
        },
        maxmsg: i64::from(header.maxmsg),
        msgsize: i64::from(header.msgsize),
        curmsgs: i64::from(header.curmsgs),
    };
    if let Some(attr) = attr {
        queue
            .nonblock
            .store(attr.flags & i64::from(O_NONBLOCK) != 0, Ordering::Release);
    }
    Ok(old)
}

#[cfg(test)]
#[path = "mq_state_ut.rs"]
mod tests;
