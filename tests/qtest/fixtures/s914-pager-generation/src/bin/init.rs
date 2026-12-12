// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S914 pager-generation controller: a waiter joins an in-flight writeback, the joined generation
//! fails, a successful retry completes before the waiter is allowed to run, and the waiter must
//! still observe the generation it joined. The waiter process runs at nice 19; two nice-0 spinner
//! threads keep the boot CPU busy so the woken waiter cannot resume before the retry completes.

#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, map, prot};
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_rt::sys::{syscall3, syscall6};
use raven_rt::thread;
use raven_s914_pager::{
    MS_SYNC, O_RDWR, PAGE, call, fail, handle_close, map_object, msync, nanosleep, open, proc_wait,
    unmap, write_word,
};

entry!(main);

const INITFS_BASE: usize = 0x1000_0000;
const RETRIES: usize = 2000;
const STATS_WORDS: usize = 5;
const STATS_BYTES: usize = STATS_WORDS * 8;
const THREAD_STACK: usize = 64 * 1024;
/// One spinner per online CPU is not enough when two land on the same CPU; keep a spare per CPU.
const SPINNERS: usize = 8;
const WORD: u64 = 0x5151_7374_6573_3931;
/// Give the waiter time to enter its `msync` before the nice-0 spinners start.
const JOIN_GRACE_NS: u64 = 300_000_000;
/// Wait for the joined writeback (2 s hold) to fail and leave retry headroom.
const RETRY_DELAY_NS: u64 = 3_000_000_000;
/// Signal values written by the waiter through the shared page.
const SIGNAL_READY: u64 = 1;
const SIGNAL_JOINING: u64 = 2;

/// Owner (gen1) result: 1 success, 2 error.
static OWNER: AtomicU32 = AtomicU32::new(0);
/// Set when the spinners must stop; only then may the nice-19 waiter run.
static STOP: AtomicU32 = AtomicU32::new(0);

fn main(_args: raven_rt::Args) -> i32 {
    let image = match map_initfs_image() {
        Ok(image) => image,
        Err(_) => fail("initfs map"),
    };
    let initfs = match Initfs::parse(image) {
        Ok(initfs) => initfs,
        Err(_) => fail("initfs parse"),
    };
    let server = match spawn_child(&initfs, "/server", &["/server"]) {
        Ok(server) => server,
        Err(_) => fail("server spawn"),
    };
    let stats = match open_retry("pager:stats") {
        Ok(handle) => handle,
        Err(_) => fail("server register"),
    };
    let object = match open_retry("pager:gen") {
        Ok(handle) => handle,
        Err(_) => fail("gen open"),
    };
    let signal = match open_retry("pager:signal") {
        Ok(handle) => handle,
        Err(_) => fail("signal open"),
    };
    let signal_address = match map_object(signal, 0, PAGE, prot::READ | prot::WRITE, true) {
        Ok(address) => address,
        Err(_) => fail("signal map"),
    };
    let address = match map_object(object, 0, PAGE, prot::READ | prot::WRITE, true) {
        Ok(address) => address,
        Err(_) => fail("gen map"),
    };
    // SAFETY: `address` is this process's one-page writable shared mapping.
    unsafe {
        write_word(address, WORD);
    }
    let waiter = match spawn_child(&initfs, "/waiter", &["/waiter"]) {
        Ok(waiter) => waiter,
        Err(_) => fail("waiter spawn"),
    };
    if wait_signal(signal_address, SIGNAL_READY).is_err() {
        fail("waiter ready");
    }
    OWNER.store(0, Ordering::Release);
    let owner = match thread::spawn(owner_thread, address, THREAD_STACK) {
        Ok(owner) => owner,
        Err(_) => fail("owner thread"),
    };
    if wait_signal(signal_address, SIGNAL_JOINING).is_err() {
        fail("waiter joining");
    }
    // The waiter has entered its syscall in this grace window; only then may it be starved.
    let _ = nanosleep(JOIN_GRACE_NS);
    let mut spinners: [Option<thread::Thread>; SPINNERS] = core::array::from_fn(|_| None);
    for slot in &mut spinners {
        *slot = Some(match thread::spawn(spinner_thread, 0, THREAD_STACK) {
            Ok(spinner) => spinner,
            Err(_) => fail("spinner thread"),
        });
    }
    let _ = nanosleep(RETRY_DELAY_NS);
    if msync(address, PAGE, MS_SYNC).is_err() {
        fail("retry sync");
    }
    println!("s914: retry done");
    // Only now may the nice-19 waiter run; the joined generation is long terminal.
    STOP.store(1, Ordering::Release);
    if owner.join().is_err() {
        fail("owner join");
    }
    for spinner in spinners.into_iter().flatten() {
        if spinner.join().is_err() {
            fail("spinner join");
        }
    }
    let waiter_code = match proc_wait(waiter) {
        Ok(code) => code,
        Err(_) => fail("waiter wait"),
    };
    if waiter_code != 0 {
        fail("waiter result");
    }
    // Let the child's teardown unwind the kernel stack that may still hold the last pager
    // object reference before this process reports the global S17 baseline.
    let _ = nanosleep(200_000_000);
    if OWNER.load(Ordering::Acquire) != 2 {
        fail("owner result");
    }
    let counters = match query_stats(stats) {
        Ok(counters) => counters,
        Err(_) => fail("stats read"),
    };
    if counters[0] < 2
        || counters[1] != 1
        || counters[2] < 1
        || counters[3] != WORD
        || counters[4] != WORD
    {
        fail("generation counters");
    }
    println!(
        "s914: pageout={} failed={} retried={} ok",
        counters[0], counters[1], counters[2]
    );
    if unmap(address, PAGE).is_err() {
        fail("gen unmap");
    }
    if unmap(signal_address, PAGE).is_err() {
        fail("signal unmap");
    }
    if call(stats, b"stop", None).is_err() {
        fail("server stop");
    }
    if handle_close(object).is_err()
        || handle_close(signal).is_err()
        || handle_close(stats).is_err()
    {
        fail("handle close");
    }
    let _ = proc_wait(server);
    // The provider's own teardown may still hold the pager object on its kernel stack; the
    // S17 line is the final global baseline and must observe the completed unwind.
    let _ = nanosleep(200_000_000);
    println!("s914: ok");
    0
}

/// Poll the shared signal page until the waiter publishes `value`.
fn wait_signal(address: usize, value: u64) -> Result<(), Errno> {
    let mut attempt = 0usize;
    while attempt < RETRIES {
        // SAFETY: `address` maps one writable shared page for this process.
        let current = unsafe { core::ptr::read_volatile(address as *const u64) };
        if current == value {
            return Ok(());
        }
        let _ = nanosleep(1_000_000);
        attempt = attempt.saturating_add(1);
    }
    Err(Errno::ETIMEDOUT)
}

fn owner_thread(address: usize) {
    let result = msync(address, PAGE, MS_SYNC);
    OWNER.store(if result.is_ok() { 1 } else { 2 }, Ordering::Release);
    match result {
        Ok(()) => println!("s914: owner success"),
        Err(_) => println!("s914: owner eio"),
    }
}

fn spinner_thread(_arg: usize) {
    while STOP.load(Ordering::Acquire) == 0 {
        core::hint::spin_loop();
    }
}

fn query_stats(file: Handle) -> Result<[u64; STATS_WORDS], Errno> {
    let mut buffer = [0u8; STATS_BYTES];
    let length = call(file, b"stats", Some(&mut buffer))?;
    if length != STATS_BYTES {
        return Err(Errno::EIO);
    }
    let mut words = [0u64; STATS_WORDS];
    for (index, word) in words.iter_mut().enumerate() {
        let mut bytes = [0u8; 8];
        let start = index.saturating_mul(8);
        bytes.copy_from_slice(&buffer[start..start.saturating_add(8)]);
        *word = u64::from_le_bytes(bytes);
    }
    Ok(words)
}

fn spawn_child(initfs: &Initfs<'_>, path: &str, args: &[&str]) -> Result<Handle, Errno> {
    let options = SpawnOptions { args, env: &[] };
    match spawn(initfs, path, &options) {
        Ok(child) => Ok(child),
        Err(raven_spawn::SpawnError::NotFound) => Err(Errno::ENOENT),
        Err(raven_spawn::SpawnError::BadElf(_)) => Err(Errno::ENOEXEC),
        Err(raven_spawn::SpawnError::TooLarge) => Err(Errno::ENOMEM),
        Err(raven_spawn::SpawnError::Sys(error)) => Err(error),
        Err(_) => Err(Errno::EIO),
    }
}

fn open_retry(path: &str) -> Result<Handle, Errno> {
    let mut attempt = 0usize;
    while attempt < RETRIES {
        match open(path, O_RDWR) {
            Ok(handle) => return Ok(handle),
            Err(Errno::ENOENT) => {
                let _ = nanosleep(1_000_000);
                attempt = attempt.saturating_add(1);
            }
            Err(error) => return Err(error),
        }
    }
    Err(Errno::ETIMEDOUT)
}

fn map_initfs_image() -> Result<&'static [u8], Errno> {
    let page = raven_s914_pager::result(unsafe {
        syscall6(
            raven_abi::syscall::Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            Handle::INITFS.0 as usize,
            0,
            0,
            PAGE,
            prot::READ,
        )
    })?;
    // SAFETY: the mapping is one readable page; the C7 header puts total_size at byte 40.
    let total = unsafe { ((page + 40) as *const u64).read_unaligned() as usize };
    let _ = raven_s914_pager::result(unsafe {
        syscall3(
            raven_abi::syscall::Syscall::UNMAP as usize,
            Handle::SELF_PROC.0 as usize,
            page,
            PAGE,
        )
    });
    if total == 0 || !total.is_multiple_of(PAGE) {
        return Err(Errno::EINVAL);
    }
    let base = raven_s914_pager::result(unsafe {
        syscall6(
            raven_abi::syscall::Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            Handle::INITFS.0 as usize,
            0,
            INITFS_BASE,
            total,
            map::pack(prot::READ, map::FIXED),
        )
    })?;
    // SAFETY: the loader mapped the validated initfs bytes at `base` for `total` bytes.
    Ok(unsafe { core::slice::from_raw_parts(base as *const u8, total) })
}
