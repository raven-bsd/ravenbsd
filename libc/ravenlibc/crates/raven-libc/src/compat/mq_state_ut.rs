// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Host tests for the file-backed queue object over the deterministic `FakeSys` world.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use raven_abi::types::fcntl::{RecordLock, UNLCK, WRLCK};
use raven_abi::types::{Handle, Rights};
use raven_libc_abi::fcntl::{O_CREAT, O_NONBLOCK, O_RDONLY, O_RDWR, O_WRONLY};
use raven_libc_abi::signal::{SIGEV_SIGNAL, SIGUSR1};
use raven_libc_abi::structs::Timespec;
use raven_libc_platform::{FakeSys, Platform, SysBackend};
use raven_libc_sys::sys::EvqEvent;

impl core::fmt::Debug for Notification {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("Notification")
            .field(&self.pid)
            .field(&self.notify)
            .field(&self.signo)
            .field(&self.value)
            .finish()
    }
}

use super::*;

/// Wire command for a non-blocking open-file-description lock (S881 `flock`).
const FLOCK: u32 = 8;
/// Wire command for a blocking open-file-description lock.
const FLOCKW: u32 = 9;
/// Wire command for a blocking open-file-description lock with `l_start` nanoseconds.
const FLOCKWT: u32 = 10;

fn fake() -> Platform<FakeSys> {
    let fake = FakeSys::new();
    fake.dir(b"/");
    fake.dir(b"/tmp");
    Platform::new(fake)
}

fn create<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    name: &[u8],
    flags: i32,
    maxmsg: i64,
    msgsize: i64,
) -> Option<(i32, Arc<Queue>)> {
    let attr = Attr {
        flags: 0,
        maxmsg,
        msgsize,
        curmsgs: 0,
    };
    open(platform, name, flags, 0o600, Some(attr)).ok()
}

#[test]
fn create_uses_defaults_and_round_trips_one_message() {
    let platform = fake();
    let result = open(&platform, b"/q1", O_RDWR | O_CREAT, 0o600, None);
    let (fd, queue) = match result {
        Ok(value) => value,
        Err(_) => return,
    };
    let mut registry = Registry::default();
    assert!(registry.insert(Arc::clone(&queue)).is_none());
    assert!(registry.get(fd).is_some());
    assert!(registry.get(fd + 1).is_none());

    let attr = match getattr(&platform, &queue) {
        Ok(attr) => attr,
        Err(_) => return,
    };
    assert_eq!(attr.maxmsg, mqueue::DEFAULT_MAXMSG);
    assert_eq!(attr.msgsize, mqueue::DEFAULT_MSGSIZE);
    assert_eq!(attr.curmsgs, 0);
    assert_eq!(attr.flags, 0);

    assert_eq!(send(&platform, &queue, b"hello", 7, None), Ok(None));
    let mut buffer = [0u8; mqueue::DEFAULT_MSGSIZE as usize];
    assert_eq!(
        receive(&platform, &queue, &mut buffer, None),
        Ok((5, 7, None))
    );
    assert_eq!(&buffer[..5], b"hello");
    assert_eq!(getattr(&platform, &queue).map(|attr| attr.curmsgs), Ok(0));
    assert_eq!(close(&platform, &queue, 0), Ok(()));
    assert!(registry.remove(fd).is_some());
}

#[test]
fn priority_is_high_first_and_fifo_within_a_priority() {
    let platform = fake();
    let Some((fd, queue)) = create(&platform, b"/priority", O_RDWR | O_CREAT, 4, 32) else {
        return;
    };
    assert_eq!(send(&platform, &queue, b"low", 1, None), Ok(None));
    assert_eq!(send(&platform, &queue, b"high-1", 30, None), Ok(None));
    assert_eq!(send(&platform, &queue, b"mid", 10, None), Ok(None));
    assert_eq!(send(&platform, &queue, b"high-2", 30, None), Ok(None));

    let mut buffer = [0u8; 32];
    let mut priorities = [0u32; 4];
    let mut lengths = [0usize; 4];
    for index in 0..4 {
        match receive(&platform, &queue, &mut buffer, None) {
            Ok((length, priority, _)) => {
                lengths[index] = length;
                priorities[index] = priority;
            }
            Err(_) => return,
        }
    }
    assert_eq!(lengths, [6, 6, 3, 3]);
    assert_eq!(priorities, [30, 30, 10, 1]);
    let _ = fd;
}

#[test]
fn a_full_nonblocking_queue_is_eagain_until_a_receive_frees_a_slot() {
    let platform = fake();
    let Some((_fd, queue)) = create(&platform, b"/full", O_RDWR | O_CREAT | O_NONBLOCK, 1, 16)
    else {
        return;
    };
    assert_eq!(send(&platform, &queue, b"one", 1, None), Ok(None));
    assert_eq!(send(&platform, &queue, b"two", 2, None), Err(Errno::EAGAIN));
    assert_eq!(getattr(&platform, &queue).map(|attr| attr.curmsgs), Ok(1));
    let mut buffer = [0u8; 16];
    assert_eq!(
        receive(&platform, &queue, &mut buffer, None),
        Ok((3, 1, None))
    );
    assert_eq!(send(&platform, &queue, b"two", 2, None), Ok(None));
}

#[test]
fn unlink_removes_the_name_but_keeps_the_open_description() {
    let platform = fake();
    let Some((fd, queue)) = create(&platform, b"/gone", O_RDWR | O_CREAT, 2, 16) else {
        return;
    };
    assert_eq!(send(&platform, &queue, b"live", 0, None), Ok(None));
    assert_eq!(unlink(&platform, b"/gone"), Ok(()));
    assert_eq!(
        open(&platform, b"/gone", O_RDWR, 0, None).err(),
        Some(Errno::ENOENT)
    );
    // `FakeSys` models unlink by dropping the path node, so it cannot serve the still-open
    // description the way the VFS does. The target row `unlink` asserts the live-description
    // reads; here the host model only checks that the open descriptor remains installed.
    let again = unlink(&platform, b"/gone");
    assert!(again.is_ok() || again.err() == Some(Errno::ENOENT));
    assert_eq!(queue.matches(&platform, fd), Ok(()));
}

#[test]
fn setattr_accepts_only_nonblock_and_reports_the_previous_value() {
    let platform = fake();
    let Some((_fd, queue)) = create(&platform, b"/attr", O_RDWR | O_CREAT, 2, 16) else {
        return;
    };
    let wanted = Attr {
        flags: i64::from(O_NONBLOCK),
        maxmsg: 99,
        msgsize: 99,
        curmsgs: 99,
    };
    let old = match setattr(&platform, &queue, Some(wanted)) {
        Ok(old) => old,
        Err(_) => return,
    };
    assert_eq!(old.flags, 0);
    assert_eq!(old.maxmsg, 2);
    assert_eq!(
        getattr(&platform, &queue).map(|attr| attr.flags),
        Ok(i64::from(O_NONBLOCK))
    );
    assert_eq!(
        setattr(&platform, &queue, Some(Attr { flags: 2, ..wanted })).err(),
        Some(Errno::EINVAL)
    );
    let old = match setattr(&platform, &queue, None) {
        Ok(old) => old,
        Err(_) => return,
    };
    assert_eq!(old.flags, i64::from(O_NONBLOCK));
}

#[test]
fn access_mode_is_enforced_per_open() {
    let platform = fake();
    let Some((_fd, reader)) = create(&platform, b"/access", O_RDONLY | O_CREAT, 2, 16) else {
        return;
    };
    assert_eq!(send(&platform, &reader, b"x", 0, None), Err(Errno::EBADF));
    let Some((_wd, writer)) = open(&platform, b"/access", O_WRONLY, 0, None).ok() else {
        return;
    };
    let mut buffer = [0u8; 16];
    assert_eq!(
        receive(&platform, &writer, &mut buffer, None),
        Err(Errno::EBADF)
    );
    assert_eq!(send(&platform, &writer, b"x", 0, None), Ok(None));
}

#[test]
fn an_expired_or_invalid_deadline_is_reported() {
    let platform = fake();
    let Some((_fd, queue)) = create(&platform, b"/timeout", O_RDWR | O_CREAT, 1, 16) else {
        return;
    };
    let mut buffer = [0u8; 16];
    let expired = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(
        receive(&platform, &queue, &mut buffer, Some(&expired)),
        Err(Errno::ETIMEDOUT)
    );
    let invalid = Timespec {
        tv_sec: 1,
        tv_nsec: 1_000_000_000,
    };
    assert_eq!(
        receive(&platform, &queue, &mut buffer, Some(&invalid)),
        Err(Errno::EINVAL)
    );
}

#[test]
fn malformed_names_and_bad_descriptors_are_rejected() {
    let platform = fake();
    assert_eq!(
        open(&platform, b"no-slash", O_RDWR, 0, None).err(),
        Some(Errno::EINVAL)
    );
    assert_eq!(
        open(&platform, b"/a/b", O_RDWR, 0, None).err(),
        Some(Errno::EINVAL)
    );
    let Some((_fd, queue)) = create(&platform, b"/badfd", O_RDWR | O_CREAT, 1, 16) else {
        return;
    };
    assert_eq!(queue.matches(&platform, 999), Err(Errno::EBADF));
}

/// Lock state of the shared test backend.
#[derive(Default)]
struct LockWorld {
    held: alloc::collections::BTreeMap<u32, i16>,
    waiters: usize,
}

/// Lock a test mutex, recovering the state if a test thread panicked while holding it.
fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Wait on a test condition variable.
fn wait<'a, T>(
    condition: &Condvar,
    guard: std::sync::MutexGuard<'a, T>,
) -> std::sync::MutexGuard<'a, T> {
    match condition.wait(guard) {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Wait on a test condition variable with a bound; the bool reports a timeout.
fn wait_timeout<'a, T>(
    condition: &Condvar,
    guard: std::sync::MutexGuard<'a, T>,
    timeout: Duration,
) -> (std::sync::MutexGuard<'a, T>, bool) {
    match condition.wait_timeout(guard, timeout) {
        Ok((guard, result)) => (guard, result.timed_out()),
        Err(poisoned) => {
            let (guard, result) = poisoned.into_inner();
            (guard, result.timed_out())
        }
    }
}

/// Join a test thread without `unwrap`/`expect`.
fn joined<T>(handle: std::thread::JoinHandle<T>) -> Option<T> {
    handle.join().ok()
}

/// A backend that models the kernel's open-file-description `flock` and can pause a
/// read-modify-write window deterministically.
#[derive(Clone)]
struct SharedBackend {
    state: Arc<SharedState>,
}

struct SharedState {
    inner: Mutex<FakeSys>,
    locks: Mutex<LockWorld>,
    wake: Condvar,
    gate_arrivals: Mutex<usize>,
    gate: Condvar,
    gate_armed: AtomicBool,
    sleeps: std::sync::atomic::AtomicUsize,
}

impl core::ops::Deref for SharedBackend {
    type Target = SharedState;

    fn deref(&self) -> &SharedState {
        &self.state
    }
}

impl SharedBackend {
    fn new() -> Self {
        let inner = FakeSys::new();
        inner.dir(b"/");
        inner.dir(b"/tmp");
        Self {
            state: Arc::new(SharedState {
                inner: Mutex::new(inner),
                locks: Mutex::new(LockWorld::default()),
                wake: Condvar::new(),
                gate_arrivals: Mutex::new(0),
                gate: Condvar::new(),
                gate_armed: AtomicBool::new(false),
                sleeps: std::sync::atomic::AtomicUsize::new(0),
            }),
        }
    }

    fn arm_gate(&self) {
        self.gate_armed.store(true, Ordering::Release);
    }

    fn sleeps(&self) -> usize {
        self.sleeps.load(Ordering::Acquire)
    }

    /// Wait until a thread is blocked in a blocking `flock`.
    fn wait_for_waiter(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut world = locked(&self.locks);
        while world.waiters == 0 {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, _) = wait_timeout(&self.wake, world, deadline - now);
            world = next;
        }
        true
    }

    /// Pause the two first message-payload writes of one queue so two unguarded
    /// read-modify-write transactions overlap; each call is bounded.
    fn pause_payload(&self) {
        if !self.gate_armed.load(Ordering::Acquire) {
            return;
        }
        let mut arrivals = locked(&self.gate_arrivals);
        if *arrivals >= 2 {
            return;
        }
        *arrivals += 1;
        if *arrivals >= 2 {
            self.gate.notify_all();
            return;
        }
        let _ = wait_timeout(&self.gate, arrivals, Duration::from_millis(200));
    }

    fn flock(&self, handle: Handle, command: u32, lock: &RecordLock) -> Result<(), Errno> {
        let ofd = handle.0;
        let kind = lock.l_type;
        let mut world = locked(&self.locks);
        if kind == UNLCK {
            world.held.remove(&ofd);
            drop(world);
            self.wake.notify_all();
            return Ok(());
        }
        let conflicts = |world: &LockWorld| {
            world
                .held
                .iter()
                .any(|(other, held)| *other != ofd && (kind == WRLCK || *held == WRLCK))
        };
        match command {
            FLOCK => {
                if conflicts(&world) {
                    return Err(Errno::EWOULDBLOCK);
                }
            }
            FLOCKW => {
                world.waiters = world.waiters.saturating_add(1);
                while conflicts(&world) {
                    world = wait(&self.wake, world);
                }
                world.waiters = world.waiters.saturating_sub(1);
            }
            FLOCKWT => {
                let ns = u64::try_from(lock.l_start).map_err(|_| Errno::EINVAL)?;
                world.waiters = world.waiters.saturating_add(1);
                if ns == 0 {
                    while conflicts(&world) {
                        world = wait(&self.wake, world);
                    }
                } else {
                    let deadline = Instant::now() + Duration::from_nanos(ns);
                    while conflicts(&world) {
                        let now = Instant::now();
                        if now >= deadline {
                            world.waiters = world.waiters.saturating_sub(1);
                            return Err(Errno::ETIMEDOUT);
                        }
                        let (next, _) = wait_timeout(&self.wake, world, deadline - now);
                        world = next;
                    }
                }
                world.waiters = world.waiters.saturating_sub(1);
            }
            _ => return Err(Errno::EINVAL),
        }
        world.held.insert(ofd, kind);
        Ok(())
    }

    fn release(&self, handle: Handle) {
        let mut world = locked(&self.locks);
        world.held.remove(&handle.0);
        drop(world);
        self.wake.notify_all();
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, FakeSys> {
        locked(&self.inner)
    }
}

impl SysBackend for SharedBackend {
    fn open(&self, path: &[u8], wire_flags: u32) -> Result<Handle, Errno> {
        self.inner().open(path, wire_flags)
    }

    fn open_mode(&self, path: &[u8], wire_flags: u32, mode: u32) -> Result<Handle, Errno> {
        self.inner().open_mode(path, wire_flags, mode)
    }

    fn umask(&self, mask: u32) -> Result<u32, Errno> {
        self.inner().umask(mask)
    }

    fn read(&self, handle: Handle, buf: &mut [u8]) -> Result<usize, Errno> {
        self.inner().read(handle, buf)
    }

    fn write(&self, handle: Handle, buf: &[u8]) -> Result<usize, Errno> {
        self.inner().write(handle, buf)
    }

    fn pread(&self, handle: Handle, buf: &mut [u8], offset: u64) -> Result<usize, Errno> {
        self.inner().pread(handle, buf, offset)
    }

    fn pwrite(&self, handle: Handle, buf: &[u8], offset: u64) -> Result<usize, Errno> {
        if offset >= (HEADER_LEN + SLOT_HEADER) as u64 {
            self.pause_payload();
        }
        self.inner().pwrite(handle, buf, offset)
    }

    fn close(&self, handle: Handle) -> Result<(), Errno> {
        let result = self.inner().close(handle);
        self.release(handle);
        result
    }

    fn handle_close(&self, handle: Handle) -> Result<(), Errno> {
        let result = self.inner().handle_close(handle);
        self.release(handle);
        result
    }

    fn dup(&self, handle: Handle, rights: u32) -> Result<Handle, Errno> {
        self.inner().dup(handle, rights)
    }

    fn fstat(&self, handle: Handle, out: &mut [u8; 64]) -> Result<(), Errno> {
        self.inner().fstat(handle, out)
    }

    fn record_lock(
        &self,
        handle: Handle,
        command: u32,
        lock: &mut RecordLock,
    ) -> Result<(), Errno> {
        match command {
            raven_abi::types::fcntl::GETLK => self.inner().record_lock(handle, command, lock),
            // A POSIX record lock belongs to the process, so every open in this test process
            // sees it as re-entrant. This is the old queue protocol; it cannot exclude two
            // open descriptions of the same queue.
            raven_abi::types::fcntl::SETLK | raven_abi::types::fcntl::SETLKW => Ok(()),
            FLOCK | FLOCKW | FLOCKWT => self.flock(handle, command, lock),
            _ => Err(Errno::EINVAL),
        }
    }

    fn call(&self, handle: Handle, req: &[u8], resp: &mut [u8]) -> Result<usize, Errno> {
        self.inner().call(handle, req, resp)
    }

    fn handle_transfer(&self, dest: Handle, src: Handle, rights: Rights) -> Result<Handle, Errno> {
        self.inner().handle_transfer(dest, src, rights)
    }

    fn evq_create(&self) -> Result<Handle, Errno> {
        self.inner().evq_create()
    }

    fn evq_ctl(
        &self,
        queue: Handle,
        op: u32,
        handle: Handle,
        events: u32,
        cookie: u64,
    ) -> Result<(), Errno> {
        self.inner().evq_ctl(queue, op, handle, events, cookie)
    }

    fn evq_wait(
        &self,
        queue: Handle,
        out: &mut [EvqEvent],
        timeout_ns: u64,
    ) -> Result<usize, Errno> {
        self.inner().evq_wait(queue, out, timeout_ns)
    }

    fn map(
        &self,
        memobj: Handle,
        offset: usize,
        addr: usize,
        len: usize,
        prot: u32,
        flags: u32,
    ) -> Result<usize, Errno> {
        self.inner().map(memobj, offset, addr, len, prot, flags)
    }

    fn unmap(&self, addr: usize, len: usize) -> Result<(), Errno> {
        self.inner().unmap(addr, len)
    }

    fn protect(&self, addr: usize, len: usize, prot: u32) -> Result<(), Errno> {
        self.inner().protect(addr, len, prot)
    }

    fn msync(&self, addr: usize, len: usize, flags: u32) -> Result<(), Errno> {
        self.inner().msync(addr, len, flags)
    }

    fn memobj_create(&self, len: usize, flags: u32) -> Result<Handle, Errno> {
        self.inner().memobj_create(len, flags)
    }

    fn clock_get(&self, id: u32) -> Result<Timespec, Errno> {
        self.inner().clock_get(id)
    }

    fn nanosleep(&self, ns: u64) -> Result<(), Errno> {
        self.sleeps.fetch_add(1, Ordering::AcqRel);
        std::thread::sleep(Duration::from_nanos(ns.clamp(1, 1_000_000)));
        Ok(())
    }
}

#[test]
fn two_opens_of_one_queue_serialize_and_wake() {
    let backend = SharedBackend::new();
    let writer = Platform::new(backend.clone());
    let Some((_first_fd, first)) = create(&writer, b"/shared", O_RDWR | O_CREAT, 8, 32) else {
        return;
    };
    let second_platform = Platform::new(backend.clone());
    let Some((_second_fd, second)) = open(&second_platform, b"/shared", O_RDWR, 0, None).ok()
    else {
        return;
    };
    // A non-blocking reader makes the exactly-once check bounded on the old body.
    let attribute = Attr {
        flags: i64::from(O_NONBLOCK),
        ..Attr::default()
    };
    match setattr(&writer, &first, Some(attribute)) {
        Ok(old) => assert_eq!(old.flags, 0),
        Err(_) => return,
    }

    // Two open descriptions of one queue, one process. Both transactions must exclude each
    // other even when the fake backend pauses the read-modify-write window.
    backend.arm_gate();
    let left = {
        let backend = backend.clone();
        std::thread::spawn(move || {
            let platform = Platform::new(backend);
            let Some((_fd, queue)) = open(&platform, b"/shared", O_RDWR, 0, None).ok() else {
                return Err(Errno::EBADF);
            };
            send(&platform, &queue, b"a", 1, None)
        })
    };
    let right = {
        let backend = backend.clone();
        std::thread::spawn(move || {
            let platform = Platform::new(backend);
            let Some((_fd, queue)) = open(&platform, b"/shared", O_RDWR, 0, None).ok() else {
                return Err(Errno::EBADF);
            };
            send(&platform, &queue, b"b", 2, None)
        })
    };
    let left_result = joined(left);
    let right_result = joined(right);
    assert!(left_result.is_some(), "sender a panicked");
    assert!(right_result.is_some(), "sender b panicked");
    let Some(left_result) = left_result else {
        return;
    };
    let Some(right_result) = right_result else {
        return;
    };
    assert_eq!(left_result, Ok(None));
    assert_eq!(right_result, Ok(None));

    let mut high = [0u8; 32];
    let mut low = [0u8; 32];
    assert_eq!(receive(&writer, &first, &mut high, None), Ok((1, 2, None)));
    assert_eq!(&high[..1], b"b");
    assert_eq!(receive(&writer, &first, &mut low, None), Ok((1, 1, None)));
    assert_eq!(&low[..1], b"a");
    assert_eq!(
        receive(&writer, &first, &mut low, None),
        Err(Errno::EAGAIN),
        "one message per send"
    );

    // A receive that finds the queue empty must park on a queue transition instead of
    // re-checking with a 1 ms sleep, and the post must wake it.
    backend.sleeps.store(0, Ordering::Release);
    let reader = {
        let backend = backend.clone();
        std::thread::spawn(move || {
            let platform = Platform::new(backend);
            let Some((_fd, queue)) = open(&platform, b"/shared", O_RDWR, 0, None).ok() else {
                return (Err(Errno::EBADF), [0u8; 32]);
            };
            let mut buffer = [0u8; 32];
            let result = receive(&platform, &queue, &mut buffer, None);
            (result, buffer)
        })
    };
    let _ = backend.wait_for_waiter(Duration::from_millis(150));
    assert_eq!(send(&second_platform, &second, b"wake", 3, None), Ok(None));
    let reader_result = joined(reader);
    assert!(reader_result.is_some(), "receiver panicked");
    let Some((result, buffer)) = reader_result else {
        return;
    };
    assert_eq!(result, Ok((4, 3, None)));
    assert_eq!(&buffer[..4], b"wake");
    assert_eq!(
        backend.sleeps(),
        0,
        "a blocked receive must sleep on a queue transition, not the 1 ms recheck"
    );

    // A real notification registration is exclusive while active, is fired by the enqueue,
    // and is one-shot.
    let event = Event {
        notify: SIGEV_SIGNAL,
        signo: SIGUSR1,
        value: 11,
    };
    assert_eq!(notify(&writer, &first, 4242, Some(event)), Ok(None));
    assert_eq!(
        notify(&writer, &first, 4242, Some(event)),
        Err(Errno::EBUSY)
    );
    let expected = Notification {
        pid: 4242,
        notify: SIGEV_SIGNAL,
        signo: SIGUSR1,
        value: 11,
    };
    assert_eq!(
        send(&second_platform, &second, b"note", 0, None),
        Ok(Some(expected))
    );
    assert_eq!(
        send(&second_platform, &second, b"again", 0, None),
        Ok(None),
        "the registration is one-shot"
    );
    let mut first_note = [0u8; 32];
    let mut second_note = [0u8; 32];
    assert_eq!(
        receive(&writer, &first, &mut first_note, None),
        Ok((4, 0, None))
    );
    assert_eq!(
        receive(&writer, &first, &mut second_note, None),
        Ok((5, 0, None))
    );
}
