// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Unit tests for [`crate::block_io`]: items vs bytes, the direct-read bypass, short writes
//! and the overflow checks.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::bool_assert_comparison,
    clippy::undocumented_unsafe_blocks,
    clippy::uninlined_format_args
)]

use core::sync::atomic::AtomicI32;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

use raven_libc_abi::errno::Errno;

use super::*;
use crate::fake_ut::{FakeEnv, leaked_state, open_file};
use crate::traits::{Lock, StatLite, SysFile};

fn read_state(data: &[u8]) -> &'static crate::state::State<FakeEnv> {
    let state = leaked_state();
    state.env().add_file(b"/f", data, 1024);
    state
}

#[test]
fn fread_returns_items_and_exhausts_the_file() {
    let state = read_state(b"abcdef");
    let file = open_file(state, b"/f", b"r");
    let mut buffer = [0u8; 4];
    assert_eq!(fread(file, &mut buffer, 2, 2), Ok(2));
    assert_eq!(&buffer, b"abcd");
    let mut tail = [0u8; 4];
    assert_eq!(fread(file, &mut tail, 1, 4), Ok(2));
    assert_eq!(&tail[..2], b"ef");
}

#[test]
fn fread_large_request_bypasses_the_buffer() {
    let data: std::vec::Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
    let state = read_state(&data);
    let file = open_file(state, b"/f", b"r");
    let mut buffer = std::vec![0u8; 5000];
    assert_eq!(fread(file, &mut buffer, 1, 5000), Ok(5000));
    assert_eq!(buffer, data);
    let reads = state
        .env()
        .trace()
        .iter()
        .filter(|op| matches!(op, crate::fake_ut::Op::Read { .. }))
        .count();
    assert!(
        reads <= 2,
        "direct read should not fill the FILE buffer repeatedly: {reads}"
    );
}

#[test]
fn fread_with_zero_size_returns_zero() {
    let state = read_state(b"abc");
    let file = open_file(state, b"/f", b"r");
    let mut buffer = [0u8; 8];
    assert_eq!(fread(file, &mut buffer, 0, 8), Ok(0));
    assert_eq!(fread(file, &mut buffer, 8, 0), Ok(0));
    assert_eq!(buffer, [0u8; 8]);
}

#[test]
fn fread_overflow_is_eoverflow() {
    let state = read_state(b"abc");
    let file = open_file(state, b"/f", b"r");
    let mut buffer = [0u8; 8];
    assert_eq!(
        fread(file, &mut buffer, usize::MAX, 2),
        Err(Fail::from_int(raven_libc_abi::generated::errno::EOVERFLOW))
    );
}

#[test]
fn fwrite_returns_items_and_short_writes_stay_short() {
    let state = leaked_state();
    state.env().add_file(b"/f", b"", 1024);
    let file = open_file(state, b"/f", b"w");
    assert_eq!(fwrite(file, b"abcdef", 2, 3), Ok(3));
    crate::flush::fflush(state, Some(file)).expect("fflush");
    assert_eq!(state.env().contents(b"/f"), b"abcdef".to_vec());
}

#[test]
fn fwrite_zero_size_does_not_touch_the_stream() {
    let state = leaked_state();
    state.env().add_file(b"/f", b"", 1024);
    let file = open_file(state, b"/f", b"w");
    assert_eq!(fwrite(file, b"abc", 0, 3), Ok(0));
    assert_eq!(fwrite(file, b"abc", 3, 0), Ok(0));
    assert!(!file.st().has_pending_write());
}

#[test]
fn fwrite_loops_on_a_short_gathering_write() {
    let state = leaked_state();
    state.env().add_file(b"/f", b"", 1024);
    let file = open_file(state, b"/f", b"w");
    state.env().set_max_write(3);
    let data = *b"0123456789";
    assert_eq!(fwrite(file, &data, 1, 10), Ok(10));
    crate::flush::fflush(state, Some(file)).expect("fflush");
    assert_eq!(state.env().contents(b"/f"), data.to_vec());
    let writes = state
        .env()
        .trace()
        .iter()
        .filter(|op| {
            matches!(
                op,
                crate::fake_ut::Op::Write2 { .. } | crate::fake_ut::Op::Write { .. }
            )
        })
        .count();
    assert!(writes >= 3);
}

/// The one refill gate of [`RefillEnv`].
struct Gate {
    release: bool,
}

/// The host model of the production stdio lock seam: the owner blocks inside a refill under the
/// FILE lock, and a second stream operation contends on the same word. `wait` and `wake` are
/// exactly the shell seam under test (`ShellEnv::wait`/`wake`); the pre-fix tree spins on the
/// owner word and never wakes.
struct RefillEnv {
    inner: FakeEnv,
    gate: Mutex<Gate>,
    gate_cond: Condvar,
    wait_lock: Mutex<()>,
    wait_cond: Condvar,
    spins: AtomicUsize,
    parks: AtomicUsize,
    wakes: AtomicUsize,
    reads: AtomicUsize,
}

impl RefillEnv {
    fn new() -> Self {
        Self {
            inner: FakeEnv::new(),
            gate: Mutex::new(Gate { release: false }),
            gate_cond: Condvar::new(),
            wait_lock: Mutex::new(()),
            wait_cond: Condvar::new(),
            spins: AtomicUsize::new(0),
            parks: AtomicUsize::new(0),
            wakes: AtomicUsize::new(0),
            reads: AtomicUsize::new(0),
        }
    }

    fn release_read(&self) {
        let mut gate = self.gate.lock().unwrap();
        gate.release = true;
        self.gate_cond.notify_all();
    }

    fn read_started(&self) -> usize {
        self.reads.load(Ordering::Acquire)
    }
}

impl SysFile for RefillEnv {
    fn read(&self, fd: i32, buf: &mut [u8]) -> Result<usize, Errno> {
        {
            let mut gate = self.gate.lock().unwrap();
            self.reads.fetch_add(1, Ordering::Release);
            self.gate_cond.notify_all();
            while !gate.release {
                gate = self.gate_cond.wait(gate).unwrap();
            }
        }
        self.inner.read(fd, buf)
    }

    fn write(&self, fd: i32, buf: &[u8]) -> Result<usize, Errno> {
        self.inner.write(fd, buf)
    }

    fn write2(&self, fd: i32, a: &[u8], b: &[u8]) -> Result<usize, Errno> {
        self.inner.write2(fd, a, b)
    }

    fn seek(&self, fd: i32, off: i64, whence: i32) -> Result<i64, Errno> {
        self.inner.seek(fd, off, whence)
    }

    fn close(&self, fd: i32) -> Result<(), Errno> {
        self.inner.close(fd)
    }

    fn open(&self, path: &[u8], flags: i32, mode: u32) -> Result<i32, Errno> {
        self.inner.open(path, flags, mode)
    }

    fn isatty(&self, fd: i32) -> bool {
        self.inner.isatty(fd)
    }

    fn fstat(&self, fd: i32) -> Result<StatLite, Errno> {
        self.inner.fstat(fd)
    }

    fn getfl(&self, fd: i32) -> Result<i32, Errno> {
        self.inner.getfl(fd)
    }

    fn setfl(&self, fd: i32, flags: i32) -> Result<(), Errno> {
        self.inner.setfl(fd, flags)
    }

    fn unlink(&self, path: &[u8]) -> Result<(), Errno> {
        self.inner.unlink(path)
    }

    fn rmdir(&self, path: &[u8]) -> Result<(), Errno> {
        self.inner.rmdir(path)
    }

    fn rename(&self, old: &[u8], new: &[u8]) -> Result<(), Errno> {
        self.inner.rename(old, new)
    }

    fn pipe2(&self, flags: i32) -> Result<(i32, i32), Errno> {
        self.inner.pipe2(flags)
    }

    fn random_suffix(&self, out: &mut [u8; 6]) {
        self.inner.random_suffix(out);
    }
}

impl Lock for RefillEnv {
    fn tid(&self) -> i32 {
        self.inner.tid()
    }

    fn wait(&self, word: &AtomicI32, expected: i32) {
        let mut guard = self.wait_lock.lock().unwrap();
        self.parks.fetch_add(1, Ordering::Relaxed);
        while word.load(Ordering::Acquire) == expected {
            guard = self.wait_cond.wait(guard).unwrap();
        }
    }

    fn wake(&self, _word: &AtomicI32, _n: i32) {
        self.wakes.fetch_add(1, Ordering::Relaxed);
        let _guard = self.wait_lock.lock().unwrap();
        self.wait_cond.notify_all();
    }

    fn threaded(&self) -> bool {
        self.inner.threaded()
    }
}

/// R03/R02: an owner holding the FILE lock through a blocking refill must leave the contender
/// parked on the lock seam, and the release must wake it. The pre-fix seam spins (nonzero
/// [`RefillEnv::spins`]) and leaves [`RefillEnv::wakes`] at zero, so this row fails.
#[test]
fn stdio_wait_contended_refill_parks_the_waiter() {
    let state: &'static crate::state::State<RefillEnv> = std::boxed::Box::leak(
        std::boxed::Box::new(crate::state::State::new(RefillEnv::new())),
    );
    let env = state.env();
    env.inner.add_file(b"/f", b"abcdefgh", 1024);
    let pointer = crate::open::fopen(state, b"/f", b"r").expect("fopen");
    let file = crate::raw::file_ref(pointer);

    let owner = std::thread::spawn(move || {
        let mut buffer = [0u8; 8];
        fread(file, &mut buffer, 1, 8).expect("owner fread")
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while env.read_started() == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "owner never entered the blocking refill"
        );
        std::thread::yield_now();
    }

    let contender = std::thread::spawn(move || {
        let mut buffer = [0u8; 1];
        let _ = fread(file, &mut buffer, 1, 1);
    });

    while env.parks.load(Ordering::Acquire) == 0 && env.spins.load(Ordering::Acquire) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "contender never reached the FILE lock"
        );
        std::thread::yield_now();
    }
    std::thread::sleep(std::time::Duration::from_millis(20));
    let spins_before_release = env.spins.load(Ordering::Acquire);

    env.release_read();
    let owner_count = owner.join().expect("owner thread");
    contender.join().expect("contender thread");

    assert_eq!(owner_count, 8, "owner read the whole refill");
    assert_eq!(
        spins_before_release, 0,
        "contender spun {spins_before_release} times on the FILE owner word instead of parking"
    );
    assert!(
        env.wakes.load(Ordering::Acquire) > 0,
        "release did not wake the parked contender"
    );
}

#[test]
fn fwrite_unbuffered_is_one_write() {
    let state = leaked_state();
    state.env().add_file(b"/f", b"", 1024);
    let file = open_file(state, b"/f", b"w");
    crate::setvbuf::setvbuf(file, None, crate::setvbuf::IONBF, 0).expect("setvbuf");
    state.env().clear_trace();
    assert_eq!(fwrite(file, b"hello", 1, 5), Ok(5));
    let trace = state.env().trace();
    assert_eq!(trace.len(), 1);
    assert!(matches!(
        trace[0],
        crate::fake_ut::Op::Write2 { len: 5, ret: 5, .. }
    ));
}
