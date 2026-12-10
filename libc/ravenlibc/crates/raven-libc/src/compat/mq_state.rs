// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The file-backed POSIX message-queue object.
//!
//! Raven has no kernel mqueue primitive. POSIX leaves the object representation
//! implementation-defined, so a queue is one file in the ramfs `/tmp` mount (`/tmp/mq-<name>`)
//! with a fixed header and `mq_maxmsg` fixed slots. The header carries the geometry, the current
//! message count and the next insertion sequence; a slot carries `(sequence, priority, length)`
//! and the payload. One whole-file lock, owned by the open file description, serialises every
//! description of the queue in this process and across processes. A blocked send or receive
//! releases that lock and parks in the kernel's open-file-description lock wait, so a queue
//! transition wakes it without a re-check timer; `mq_timed*` uses the timed form of the same
//! lock. The shared header also carries the single `mq_notify` registration and the count of
//! parked receivers.
//!
//! Donor: FreeBSD `sys/kern/uipc_mqueue.c` (`kern_kmq_open`, `mqueue_send`/`_mqueue_send`,
//! `mqueue_receive`/`_mqueue_recv`, `kern_kmq_setattr`, `kern_kmq_notify`, `sys_kmq_unlink`),
//! BSD-2-Clause. The donor's list insertion order (higher priority first, FIFO within a
//! priority), its error set and its one-shot notification are preserved; the storage and wait
//! mechanism are Raven's file and open-file-description lock primitives.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_abi::types::clock;
use raven_abi::types::fcntl::{RecordLock, SETLKW, UNLCK, WRLCK};
use raven_libc_abi::errno::Errno as LibcErrno;
use raven_libc_abi::fcntl::{
    O_ACCMODE, O_CLOEXEC, O_CREAT, O_EXCL, O_NONBLOCK, O_RDONLY, O_RDWR, O_WRONLY,
};
use raven_libc_abi::structs::Timespec;
use raven_libc_ipc::mqueue;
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

/// The decoded queue header.
#[derive(Clone, Copy)]
struct Header {
    maxmsg: u32,
    msgsize: u32,
    curmsgs: u32,
    /// Processes currently blocked in a receive on this queue.
    receivers: u32,
    next_seq: u64,
    total_bytes: u64,
    /// Registering process, or zero when no notification is registered.
    notifier_pid: i32,
    /// `sigev_notify` of the registration.
    notifier_notify: i32,
    /// `sigev_signo` of the registration.
    notifier_signo: i32,
    /// First `sigev_value` word of the registration.
    notifier_value: u64,
    /// Public descriptor that registered the notification.
    notifier_mqd: i32,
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

/// One registered `mq_notify` request, decoded from the caller's `struct sigevent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Event {
    /// `sigev_notify`: `SIGEV_NONE` or `SIGEV_SIGNAL`.
    pub(crate) notify: i32,
    /// `sigev_signo` for `SIGEV_SIGNAL`.
    pub(crate) signo: i32,
    /// `sigev_value.sival_int`/`sival_ptr` (the first word).
    pub(crate) value: u64,
}

/// The notification to deliver after a queue operation, if the transition fired it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Notification {
    /// Process that registered the notification.
    pub(crate) pid: i32,
    /// `sigev_notify`: `SIGEV_NONE` or `SIGEV_SIGNAL`.
    pub(crate) notify: i32,
    /// `sigev_signo` for `SIGEV_SIGNAL`.
    pub(crate) signo: i32,
    /// `sigev_value` first word.
    pub(crate) value: u64,
}

/// One open message-queue description.
pub(crate) struct Queue {
    fd: i32,
    handle: Handle,
    access: i32,
    nonblock: AtomicBool,
    maxmsg: u32,
    msgsize: u32,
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

/// `RECORD_LOCK` wire command: whole-file lock owned by the open file description.
const FLOCK: u32 = 8;
/// `RECORD_LOCK` wire command: blocking whole-file lock on the open file description.
const FLOCKW: u32 = 9;
/// `RECORD_LOCK` wire command: blocking whole-file lock with `l_start` nanoseconds.
const FLOCKWT: u32 = 10;

/// One whole-file lock on the queue file, owned by this open file description.
///
/// The lock name is the file identity inside the kernel, so every `mq_open` of the same queue
/// conflicts with every other one, in this process and across processes. The guard releases it
/// on every return path, which broadcasts the queue transition to waiters.
struct FileGuard<'a, B: SysBackend, L: Lock> {
    platform: &'a Platform<B, L>,
    handle: Handle,
}

impl<'a, B: SysBackend, L: Lock> FileGuard<'a, B, L> {
    /// Try the lock once; `None` means another description holds it.
    fn try_acquire(platform: &'a Platform<B, L>, fd: i32) -> Result<Option<Self>, Errno> {
        let reference = platform.get(fd)?;
        let handle = reference.handle();
        drop(reference);
        let mut lock = RecordLock {
            l_type: WRLCK,
            l_whence: 0,
            l_start: 0,
            l_len: 0,
            l_pid: 0,
        };
        match platform.backend().record_lock(handle, SETLKW, &mut lock) {
            Ok(()) => Ok(Some(Self { platform, handle })),
            Err(Errno::EWOULDBLOCK) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Block until the lock is free, or until the absolute realtime `timeout` expires.
    fn acquire_blocking(
        platform: &'a Platform<B, L>,
        fd: i32,
        timeout: Option<&Timespec>,
    ) -> Result<Self, Errno> {
        let (command, nanos) = match timeout {
            None => (FLOCKW, 0),
            Some(timeout) => {
                deadline_valid(timeout)?;
                match remaining_ns(platform, timeout)? {
                    None => return Err(Errno::ETIMEDOUT),
                    Some(remaining) => (
                        FLOCKWT,
                        i64::try_from(remaining).map_err(|_| Errno::EINVAL)?,
                    ),
                }
            }
        };
        let reference = platform.get(fd)?;
        let handle = reference.handle();
        drop(reference);
        let mut lock = RecordLock {
            l_type: WRLCK,
            l_whence: 0,
            l_start: nanos,
            l_len: 0,
            l_pid: 0,
        };
        platform.backend().record_lock(handle, command, &mut lock)?;
        Ok(Self { platform, handle })
    }
}

impl<B: SysBackend, L: Lock> Drop for FileGuard<'_, B, L> {
    fn drop(&mut self) {
        let mut lock = RecordLock {
            l_type: UNLCK,
            l_whence: 0,
            l_start: 0,
            l_len: 0,
            l_pid: 0,
        };
        let _ = self
            .platform
            .backend()
            .record_lock(self.handle, FLOCK, &mut lock);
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
        put_u32(&mut raw, 20, self.receivers);
        put_u64(&mut raw, 24, self.next_seq);
        put_u64(&mut raw, 32, self.total_bytes);
        put_u32(&mut raw, 40, self.notifier_pid as u32);
        put_u32(&mut raw, 44, self.notifier_notify as u32);
        put_u32(&mut raw, 48, self.notifier_signo as u32);
        put_u32(&mut raw, 52, self.notifier_mqd as u32);
        put_u64(&mut raw, 56, self.notifier_value);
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
            receivers: get_u32(raw, 20)?,
            next_seq: get_u64(raw, 24)?,
            total_bytes: get_u64(raw, 32)?,
            notifier_pid: get_u32(raw, 40)? as i32,
            notifier_notify: get_u32(raw, 44)? as i32,
            notifier_signo: get_u32(raw, 48)? as i32,
            notifier_mqd: get_u32(raw, 52)? as i32,
            notifier_value: get_u64(raw, 56)?,
        })
    }

    /// Clear the registration and return it when the queue transition fires it.
    fn take_notification(&mut self) -> Option<Notification> {
        if self.notifier_pid == 0 {
            return None;
        }
        let notification = Notification {
            pid: self.notifier_pid,
            notify: self.notifier_notify,
            signo: self.notifier_signo,
            value: self.notifier_value,
        };
        self.notifier_pid = 0;
        self.notifier_notify = 0;
        self.notifier_signo = 0;
        self.notifier_value = 0;
        self.notifier_mqd = 0;
        Some(notification)
    }

    /// A notification is due only when a process registered one and no receiver is parked.
    fn notification_due(&self) -> bool {
        self.notifier_pid != 0 && self.receivers == 0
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
        let _file = FileGuard::acquire_blocking(platform, fd, None)?;
        if created {
            let maxmsg = attr.map_or(mqueue::DEFAULT_MAXMSG, |attr| attr.maxmsg);
            let msgsize = attr.map_or(mqueue::DEFAULT_MSGSIZE, |attr| attr.msgsize);
            let header = Header {
                maxmsg: u32::try_from(maxmsg).map_err(|_| Errno::EINVAL)?,
                msgsize: u32::try_from(msgsize).map_err(|_| Errno::EINVAL)?,
                curmsgs: 0,
                receivers: 0,
                next_seq: 1,
                total_bytes: 0,
                notifier_pid: 0,
                notifier_notify: 0,
                notifier_signo: 0,
                notifier_value: 0,
                notifier_mqd: 0,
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
    });
    Ok((fd, queue))
}

/// `mq_close`: drop this process's registration, then close the public descriptor.
pub(crate) fn close<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    queue: &Queue,
    pid: i32,
) -> Result<(), Errno> {
    let cleared = (|| {
        let _file = FileGuard::acquire_blocking(platform, queue.fd, None)?;
        let mut header = read_header(platform, queue.fd)?;
        if header.notifier_pid == pid && header.notifier_mqd == queue.fd {
            header.notifier_pid = 0;
            header.notifier_notify = 0;
            header.notifier_signo = 0;
            header.notifier_value = 0;
            header.notifier_mqd = 0;
            write_header(platform, queue.fd, header)?;
        }
        Ok::<(), Errno>(())
    })();
    let closed = platform.close(queue.fd);
    cleared?;
    closed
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

/// Take the queue lock without waiting, or wait for it when another description holds it.
fn acquire_any<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
) -> Result<FileGuard<'_, B, L>, Errno> {
    match FileGuard::try_acquire(platform, fd)? {
        Some(guard) => Ok(guard),
        None => FileGuard::acquire_blocking(platform, fd, None),
    }
}

/// `mq_send`/`mq_timedsend`; returns the notification the enqueue fired, if any.
pub(crate) fn send<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    queue: &Queue,
    message: &[u8],
    priority: u32,
    timeout: Option<&Timespec>,
) -> Result<Option<Notification>, Errno> {
    if queue.access & O_ACCMODE == O_RDONLY {
        return Err(Errno::EBADF);
    }
    mqueue::validate_send(priority, message.len(), queue.msgsize()).map_err(abi)?;
    let mut blocking = false;
    loop {
        let guard = if blocking {
            FileGuard::acquire_blocking(platform, queue.fd, timeout)?
        } else {
            match FileGuard::try_acquire(platform, queue.fd)? {
                Some(guard) => guard,
                // The lock is held only for the duration of another queue transaction, never
                // across a wait, so taking it is not a queue-full condition even for
                // `O_NONBLOCK`.
                None => FileGuard::acquire_blocking(platform, queue.fd, None)?,
            }
        };
        let mut header = read_header(platform, queue.fd)?;
        if header.curmsgs < header.maxmsg {
            insert(platform, queue.fd, &mut header, message, priority)?;
            let notification = if header.notification_due() {
                header.take_notification()
            } else {
                None
            };
            write_header(platform, queue.fd, header)?;
            drop(guard);
            return Ok(notification);
        }
        drop(guard);
        if queue.nonblock() {
            return Err(Errno::EAGAIN);
        }
        blocking = true;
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

/// Drop one parked-receiver count after a timeout or interruption.
fn release_receiver<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
) -> Result<(), Errno> {
    let _guard = FileGuard::acquire_blocking(platform, fd, None)?;
    let mut header = read_header(platform, fd)?;
    header.receivers = header.receivers.saturating_sub(1);
    write_header(platform, fd, header)
}

/// `mq_receive`/`mq_timedreceive`; returns `(length, priority, notification)`.
pub(crate) fn receive<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    queue: &Queue,
    buffer: &mut [u8],
    timeout: Option<&Timespec>,
) -> Result<(usize, u32, Option<Notification>), Errno> {
    if queue.access & O_ACCMODE == O_WRONLY {
        return Err(Errno::EBADF);
    }
    mqueue::validate_receive_length(buffer.len(), queue.msgsize()).map_err(abi)?;
    let mut blocking = false;
    let mut counted = false;
    loop {
        let guard = if blocking {
            match FileGuard::acquire_blocking(platform, queue.fd, timeout) {
                Ok(guard) => guard,
                Err(error) => {
                    if counted {
                        let _ = release_receiver(platform, queue.fd);
                    }
                    return Err(error);
                }
            }
        } else {
            match FileGuard::try_acquire(platform, queue.fd)? {
                Some(guard) => guard,
                // The lock is held only for the duration of another queue transaction, never
                // across a wait, so taking it is not an empty-queue condition even for
                // `O_NONBLOCK`.
                None => FileGuard::acquire_blocking(platform, queue.fd, None)?,
            }
        };
        let mut header = read_header(platform, queue.fd)?;
        if counted {
            header.receivers = header.receivers.saturating_sub(1);
            counted = false;
        }
        if let Some((length, priority)) = take(platform, queue.fd, &mut header, buffer)? {
            let notification = if header.notification_due() && header.curmsgs > 0 {
                header.take_notification()
            } else {
                None
            };
            write_header(platform, queue.fd, header)?;
            drop(guard);
            return Ok((length, priority, notification));
        }
        if queue.nonblock() {
            write_header(platform, queue.fd, header)?;
            drop(guard);
            return Err(Errno::EAGAIN);
        }
        if !counted {
            header.receivers = header.receivers.saturating_add(1);
            counted = true;
        }
        write_header(platform, queue.fd, header)?;
        drop(guard);
        blocking = true;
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
    let _file = acquire_any(platform, queue.fd)?;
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
    let _file = acquire_any(platform, queue.fd)?;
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

/// `mq_notify`: register (`Some`) or drop (`None`) this process's notification.
pub(crate) fn notify<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    queue: &Queue,
    pid: i32,
    event: Option<Event>,
) -> Result<Option<Notification>, Errno> {
    if let Some(event) = event {
        mqueue::validate_notify(event.notify, event.signo).map_err(abi)?;
    }
    let _file = acquire_any(platform, queue.fd)?;
    let mut header = read_header(platform, queue.fd)?;
    let notification = match event {
        Some(event) => {
            if header.notifier_pid != 0 {
                return Err(Errno::EBUSY);
            }
            header.notifier_pid = pid;
            header.notifier_notify = event.notify;
            header.notifier_signo = event.signo;
            header.notifier_value = event.value;
            header.notifier_mqd = queue.fd;
            if header.curmsgs > 0 && header.receivers == 0 {
                header.take_notification()
            } else {
                None
            }
        }
        None => {
            if header.notifier_pid == pid && header.notifier_mqd == queue.fd {
                header.notifier_pid = 0;
                header.notifier_notify = 0;
                header.notifier_signo = 0;
                header.notifier_value = 0;
                header.notifier_mqd = 0;
            }
            None
        }
    };
    write_header(platform, queue.fd, header)?;
    Ok(notification)
}

#[cfg(test)]
#[path = "mq_state_ut.rs"]
mod tests;
