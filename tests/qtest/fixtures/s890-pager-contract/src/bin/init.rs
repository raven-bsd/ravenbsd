// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S890 pager-contract controller: clean-page store tracking, failed/retried writeback, a joined
//! in-flight writeback with a store during it, terminal PageIn failure, and a pager death during
//! PageOut. Every mapping is gone before the pager exits so the kernel leak counter
//! (`s17-pagecheck`) can report zero at init teardown.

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
use raven_s890_pager::{
    MS_SYNC, O_RDWR, PAGE, call, fail, handle_close, map_object, msync, nanosleep, open, proc_wait,
    unmap, write_word,
};

entry!(main);

const INITFS_BASE: usize = 0x1000_0000;
const RETRIES: usize = 2000;
const STATS_WORDS: usize = 9;
const STATS_BYTES: usize = STATS_WORDS * 8;
const THREAD_STACK: usize = 64 * 1024;
const NORMAL_IN: usize = 0;
const NORMAL_OUT: usize = 1;
const NORMAL_LAST: usize = 2;
const FAIL_OUT: usize = 3;
const FAIL_OK: usize = 4;
const SLOW_OUT: usize = 5;
const SLOW_LAST: usize = 6;
const SLOW_FIRST: usize = 7;
const FAULT_IN: usize = 8;
const FIRST_WORD: u64 = 0x1111_2222_3333_4444;
const SECOND_WORD: u64 = 0x5555_6666_7777_8888;
const THIRD_WORD: u64 = 0x9999_aaaa_bbbb_cccc;
const FAIL_WORD: u64 = 0xdead_beef_0000_0001;
const DURING_WORD: u64 = 0xabcd_ef01_0000_0002;

/// Set by the helper thread after its sync returns: 1 success, 2 error.
static SYNC_DONE: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "exit-order")]
static EXIT_WAIT_ENTER: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "exit-order")]
static EXIT_WAIT_DONE: AtomicU32 = AtomicU32::new(0);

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
    #[cfg(feature = "exit-order")]
    {
        let gate = open_retry("pager:gate").unwrap_or_else(|_| fail("controller gate open"));
        raven_s890_pager::exit_order_map(gate).unwrap_or_else(|_| fail("controller gate map"));
        handle_close(gate).unwrap_or_else(|_| fail("controller gate close"));
    }
    let object = match open_retry("pager:object") {
        Ok(handle) => handle,
        Err(_) => fail("object open"),
    };
    clean_page_tracking(stats, object);
    if handle_close(object).is_err() {
        fail("object close");
    }
    probe(&initfs);
    let failing = match open_retry("pager:failing") {
        Ok(handle) => handle,
        Err(_) => fail("failing open"),
    };
    failed_writeback_retries(stats, failing);
    if handle_close(failing).is_err() {
        fail("failing close");
    }
    probe(&initfs);
    let slow = match open_retry("pager:slow") {
        Ok(handle) => handle,
        Err(_) => fail("slow open"),
    };
    sync_joins_writeback(stats, slow);
    if handle_close(slow).is_err() {
        fail("slow close");
    }
    probe(&initfs);
    terminal_page_in(&initfs, stats);
    probe(&initfs);
    transport_error(&initfs);
    if handle_close(stats).is_err() {
        fail("stats close");
    }
    let server_code = match proc_wait(server) {
        Ok(code) => code,
        Err(_) => fail("server wait"),
    };
    if server_code != 0 {
        fail("server exit");
    }
    match open("pager:stats", O_RDWR) {
        Err(Errno::ENOENT) => {}
        _ => fail("pager still registered"),
    }
    println!("s890: ok");
    0
}

fn probe(initfs: &Initfs<'_>) {
    let child = match spawn_child(initfs, "/probe", &["/probe"]) {
        Ok(child) => child,
        Err(_) => fail("probe spawn"),
    };
    if proc_wait(child) != Ok(0) {
        fail("probe exit");
    }
}

/// S890-R05/R03: a store after a completed writeback is seen by the next sync, and a store during
/// a writeback is not lost.
fn clean_page_tracking(stats: Handle, object: Handle) {
    let before = match query_stats(stats) {
        Ok(counters) => counters,
        Err(_) => fail("clean stats before"),
    };
    let address = match map_object(object, 0, PAGE, prot::READ | prot::WRITE, true) {
        Ok(address) => address,
        Err(_) => fail("clean map"),
    };
    println!("s890: clean map");
    // SAFETY: `address` is this process's one-page writable shared mapping.
    unsafe {
        write_word(address, FIRST_WORD);
    }
    println!("s890: clean stored");
    if msync(address, PAGE, MS_SYNC).is_err() {
        fail("clean first sync");
    }
    println!("s890: clean first sync");
    let after_first = match query_stats(stats) {
        Ok(counters) => counters,
        Err(_) => fail("clean stats first"),
    };
    if after_first[NORMAL_OUT] != before[NORMAL_OUT].saturating_add(1)
        || after_first[NORMAL_IN] != before[NORMAL_IN].saturating_add(1)
        || after_first[NORMAL_LAST] != FIRST_WORD
    {
        fail("clean first writeback not observed");
    }
    // A store through the mapping after the writeback completed must fault and mark the page
    // dirty; the next sync must write the new bytes back.
    // SAFETY: the same one-page writable mapping is still live.
    unsafe {
        write_word(address, SECOND_WORD);
    }
    println!("s890: clean restored");
    if msync(address, PAGE, MS_SYNC).is_err() {
        fail("clean second sync");
    }
    println!("s890: clean second sync");
    let after_second = match query_stats(stats) {
        Ok(counters) => counters,
        Err(_) => fail("clean stats second"),
    };
    if after_second[NORMAL_OUT] != after_first[NORMAL_OUT].saturating_add(1)
        || after_second[NORMAL_LAST] != SECOND_WORD
    {
        fail("store after writeback unseen");
    }
    if unmap(address, PAGE).is_err() {
        fail("clean unmap");
    }
    println!(
        "s890: clean store observed pageout={} word={:#x} ok",
        after_second[NORMAL_OUT], after_second[NORMAL_LAST]
    );
}

/// S890-R02: a failed PageOut is terminal and a retry starts a new operation.
fn failed_writeback_retries(stats: Handle, failing: Handle) {
    let before = match query_stats(stats) {
        Ok(counters) => counters,
        Err(_) => fail("fail stats before"),
    };
    let address = match map_object(failing, 0, PAGE, prot::READ | prot::WRITE, true) {
        Ok(address) => address,
        Err(_) => fail("fail map"),
    };
    // SAFETY: `address` is this process's one-page writable shared mapping.
    unsafe {
        write_word(address, FAIL_WORD);
    }
    match msync(address, PAGE, MS_SYNC) {
        Err(Errno::EIO) => {}
        _ => fail("failed writeback did not report eio"),
    }
    if msync(address, PAGE, MS_SYNC).is_err() {
        fail("failed writeback retry");
    }
    let after = match query_stats(stats) {
        Ok(counters) => counters,
        Err(_) => fail("fail stats after"),
    };
    if after[FAIL_OUT] != before[FAIL_OUT].saturating_add(2)
        || after[FAIL_OK] != before[FAIL_OK].saturating_add(1)
    {
        fail("failed writeback counters");
    }
    if unmap(address, PAGE).is_err() {
        fail("fail unmap");
    }
    println!(
        "s890: writeback retry pageout={} ok={} ok",
        after[FAIL_OUT], after[FAIL_OK]
    );
}

/// S890-R04/R03: a sync on a page another caller is already writing joins the in-flight I/O, and
/// a store during that writeback stays dirty for the next sync.
fn sync_joins_writeback(stats: Handle, slow: Handle) {
    let address = match map_object(slow, 0, PAGE, prot::READ | prot::WRITE, true) {
        Ok(address) => address,
        Err(_) => fail("slow map"),
    };
    // SAFETY: `address` is this process's one-page writable shared mapping.
    unsafe {
        write_word(address, THIRD_WORD);
    }
    SYNC_DONE.store(0, Ordering::Release);
    let worker = match thread::spawn(sync_thread, address, THREAD_STACK) {
        Ok(worker) => worker,
        Err(_) => fail("sync thread"),
    };
    // Let the worker enter its PageOut; the pager holds the reply for half a second.
    let _ = nanosleep(100_000_000);
    if SYNC_DONE.load(Ordering::Acquire) != 0 {
        fail("sync returned before its io");
    }
    // SAFETY: the PTE was revoked for the writeback; this store must fault and mark the page
    // dirty while the pager still owns the older bytes.
    unsafe {
        write_word(address, DURING_WORD);
    }
    if msync(address, PAGE, MS_SYNC).is_err() {
        fail("join sync");
    }
    let _ = nanosleep(10_000_000);
    if SYNC_DONE.load(Ordering::Acquire) == 0 {
        fail("msync returned before the in-flight io");
    }
    if SYNC_DONE.load(Ordering::Acquire) != 1 {
        fail("owner sync failed");
    }
    // The store that raced the writeback was not in that capture; the next sync writes it.
    if msync(address, PAGE, MS_SYNC).is_err() {
        fail("second slow sync");
    }
    if worker.join().is_err() {
        fail("sync join");
    }
    let after = match query_stats(stats) {
        Ok(counters) => counters,
        Err(_) => fail("slow stats"),
    };
    if after[SLOW_FIRST] != THIRD_WORD || after[SLOW_LAST] != DURING_WORD || after[SLOW_OUT] < 2 {
        fail("store during writeback lost");
    }
    if unmap(address, PAGE).is_err() {
        fail("slow unmap");
    }
    println!(
        "s890: joined writeback pageout={} first={:#x} last={:#x} ok",
        after[SLOW_OUT], after[SLOW_FIRST], after[SLOW_LAST]
    );
}

fn sync_thread(address: usize) {
    let result = msync(address, PAGE, MS_SYNC);
    SYNC_DONE.store(if result.is_ok() { 1 } else { 2 }, Ordering::Release);
}

/// S890-R01: a failure published while a fault waits wakes it, and a later fault on the failed
/// page reports EIO without sending another PageIn.
fn terminal_page_in(initfs: &Initfs<'_>, stats: Handle) {
    let before = match query_stats(stats) {
        Ok(counters) => counters,
        Err(_) => fail("terminal stats before"),
    };
    if spawn_fault(initfs, "pager:fault") != -10 {
        fail("terminal fault exit");
    }
    let after_first = match query_stats(stats) {
        Ok(counters) => counters,
        Err(_) => fail("terminal stats after"),
    };
    if after_first[FAULT_IN] != before[FAULT_IN].saturating_add(1) {
        fail("terminal pagein count");
    }
    // The second fault sees the terminal Failed state: EIO, no new PageIn and no sleep.
    if spawn_fault(initfs, "pager:fault") != -10 {
        fail("late fault exit");
    }
    let after_second = match query_stats(stats) {
        Ok(counters) => counters,
        Err(_) => fail("late stats after"),
    };
    if after_second[FAULT_IN] != after_first[FAULT_IN] {
        fail("late fault sent a pagein");
    }
    println!("s890: terminal pagein count={} ok", after_second[FAULT_IN]);
}

/// S890-R02: a transport error during PageOut leaves a retryable terminal state and wakes the
/// caller with EIO; a retry after the pager death reports EIO instead of a false success.
fn transport_error(initfs: &Initfs<'_>) {
    #[cfg(not(feature = "exit-order"))]
    if spawn_fault(initfs, "pager:dieout") != 0 {
        fail("transport fault exit");
    }
    #[cfg(feature = "exit-order")]
    exit_order(initfs);
    println!("s890: transport error observed ok");
}

#[cfg(feature = "exit-order")]
fn exit_order(initfs: &Initfs<'_>) {
    let child = spawn_child(initfs, "/fault-client", &["/fault-client", "pager:dieout"])
        .unwrap_or_else(|_| fail("exit-order spawn"));
    // Poll the shared flag: it is published strictly after Exited and before resource teardown.
    let mut held = false;
    for _ in 0..RETRIES {
        if unsafe { core::ptr::read_volatile(0x6600_0000 as *const u32) } == 1 {
            held = true;
            break;
        }
        let _ = nanosleep(1_000_000);
    }
    if !held {
        fail("exit retirement not held");
    }
    let mut code = -1i32;
    let pid = raven_s890_pager::result(unsafe { raven_rt::sys::syscall1(0x3E, child.0 as usize) })
        .unwrap_or_else(|_| fail("exit-order pid"));
    let ready = raven_s890_pager::result(unsafe {
        raven_rt::sys::syscall4(0x48, 0, pid, 1, &mut code as *mut i32 as usize)
    })
    .unwrap_or_else(|_| fail("exit-order wait probe"));
    if ready != 0 {
        fail("wait exposed exit before pager retirement");
    }
    let waiter = thread::spawn(exit_waiter, child.0 as usize, THREAD_STACK)
        .unwrap_or_else(|_| fail("exit-order waiter"));
    while EXIT_WAIT_ENTER.load(Ordering::Acquire) == 0 {
        raven_rt::yield_now();
    }
    // Give the admitted waiter the same held terminal state. An ungated legacy PROC_WAIT
    // returns immediately; the corrected one stays asleep until retirement is released.
    for _ in 0..1000 {
        if EXIT_WAIT_DONE.load(Ordering::Acquire) != 0 {
            fail("legacy wait exposed exit before pager retirement");
        }
        raven_rt::yield_now();
    }
    println!("s890: exit wait withheld before retirement ok");
    unsafe { core::ptr::write_volatile(0x6600_0004 as *mut u32, 1) };
    if waiter.join().is_err() || EXIT_WAIT_DONE.load(Ordering::Acquire) != 1 {
        fail("exit-order wait");
    }
    println!("s890: exit wait completed after retirement ok");
}

#[cfg(feature = "exit-order")]
fn exit_waiter(child: usize) {
    EXIT_WAIT_ENTER.store(1, Ordering::Release);
    let result = proc_wait(Handle(child as u32));
    EXIT_WAIT_DONE.store(if result == Ok(0) { 1 } else { 2 }, Ordering::Release);
}

fn spawn_fault(initfs: &Initfs<'_>, path: &str) -> i32 {
    let child = match spawn_child(initfs, "/fault-client", &["/fault-client", path]) {
        Ok(child) => child,
        Err(_) => fail("fault-client spawn"),
    };
    match proc_wait(child) {
        Ok(code) => code,
        Err(_) => fail("fault-client wait"),
    }
}

fn spawn_child(initfs: &Initfs<'_>, path: &str, args: &[&str]) -> Result<Handle, Errno> {
    let options = SpawnOptions { args, env: &[] };
    match spawn(initfs, path, &options) {
        Ok(child) => Ok(child),
        Err(raven_spawn::SpawnError::NotFound) => {
            println!("s890: spawn {path} not-found");
            Err(Errno::ENOENT)
        }
        Err(raven_spawn::SpawnError::BadElf(_)) => {
            println!("s890: spawn {path} bad-elf");
            Err(Errno::ENOEXEC)
        }
        Err(raven_spawn::SpawnError::TooLarge) => {
            println!("s890: spawn {path} too-large");
            Err(Errno::ENOMEM)
        }
        Err(raven_spawn::SpawnError::Sys(error)) => {
            println!("s890: spawn {path} sys={}", error.0);
            Err(error)
        }
        Err(_) => {
            println!("s890: spawn {path} other");
            Err(Errno::EIO)
        }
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

fn map_initfs_image() -> Result<&'static [u8], Errno> {
    let page = raven_s890_pager::result(unsafe {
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
    let _ = raven_s890_pager::result(unsafe {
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
    let base = raven_s890_pager::result(unsafe {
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
