// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! VF-13 `vm/fault-token` guest: a private pager page is faulted by a reader while a writer
//! COWs the same VA and publishes a flag. The test-only kernel hold on the read completion must
//! leave the writer's private frame intact; the reader then observes the sentinel instead of the
//! source page. The fixed VAs and the `s17-vf13-token` cmdline are the fixture contract.

#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU64, Ordering};

use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, map, prot};
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_rt::sys::{syscall3, syscall6};
use raven_rt::thread;
use raven_s891_pager::{
    O_RDWR, PAGE, call, exit, fail, memobj_create, nanosleep, open, proc_wait, read_word, result,
    unmap, write_word,
};

entry!(main);

const INITFS_BASE: usize = 0x1000_0000;
const PAGER_VA: usize = 0x5000_0000;
const FLAG_VA: usize = 0x6000_0000;
const HELD_VA: usize = 0x6000_1000;
const TLB_VA: usize = 0x7000_0000;
const THREAD_STACK: usize = 64 * 1024;
const SENTINEL: u64 = 0xfeed_face_dead_beef;
const REPLACE_SENTINEL: u64 = 0x1111_2222_3333_4444;
const STATS_WORDS: usize = 9;
const STATS_BYTES: usize = STATS_WORDS * 8;
const NORMAL_IN: usize = 0;
const RETRIES: usize = 2000;

static OWNER_VALUE: AtomicU64 = AtomicU64::new(0);
static WAITER_VALUE: AtomicU64 = AtomicU64::new(0);
static WRITE_DONE: AtomicU64 = AtomicU64::new(0);

fn main(args: raven_rt::Args) -> i32 {
    if let Some(mode @ ("mprotect" | "unmap" | "tlb")) = args.get(1) {
        child_scenario(mode);
    }
    let image = match map_initfs_image() {
        Ok(image) => image,
        Err(_) => fail("initfs map"),
    };
    let initfs = match Initfs::parse(image) {
        Ok(initfs) => initfs,
        Err(_) => fail("initfs parse"),
    };
    let _server = match spawn_child(&initfs, "/server", &["/server"]) {
        Ok(server) => server,
        Err(_) => fail("server spawn"),
    };
    let object = open_retry("pager:object");
    let stats = open_retry("pager:stats");
    let object = match object {
        Ok(handle) => handle,
        Err(_) => fail("object open"),
    };
    let stats = match stats {
        Ok(handle) => handle,
        Err(_) => fail("stats open"),
    };
    if let Err(_) = map_fixed(object, PAGER_VA, PAGE, prot::READ | prot::WRITE) {
        fail("pager map");
    }
    let flag = match memobj_create(PAGE, 0) {
        Ok(handle) => handle,
        Err(_) => fail("flag memobj"),
    };
    if let Err(_) = map_fixed(flag, FLAG_VA, PAGE, prot::READ | prot::WRITE) {
        fail("flag map");
    }
    // SAFETY: the flag page is a present private anonymous page in this process.
    unsafe { write_word(FLAG_VA, 0) };

    let owner = match thread::spawn(owner_read_thread, PAGER_VA, THREAD_STACK) {
        Ok(thread) => thread,
        Err(_) => fail("owner read spawn"),
    };
    let waiter = match thread::spawn(waiter_read_thread, PAGER_VA, THREAD_STACK) {
        Ok(thread) => thread,
        Err(_) => fail("waiter read spawn"),
    };
    let mut started = false;
    for _ in 0..RETRIES {
        let words = match query_stats(stats) {
            Ok(words) => words,
            Err(_) => fail("stats read"),
        };
        if words[NORMAL_IN] > 0 {
            started = true;
            break;
        }
        let _ = nanosleep(1_000_000);
    }
    if !started {
        fail("pagein did not start");
    }
    // Let the joined read reach the kernel's held PageIn wait; the hold is the fixture barrier.
    let _ = nanosleep(10_000_000);
    let writer = match thread::spawn(write_thread, PAGER_VA, THREAD_STACK) {
        Ok(thread) => thread,
        Err(_) => fail("writer spawn"),
    };
    if owner.join().is_err() {
        fail("owner join");
    }
    if waiter.join().is_err() {
        fail("waiter join");
    }
    if writer.join().is_err() {
        fail("writer join");
    }
    if WRITE_DONE.load(Ordering::Acquire) == 0 {
        fail("writer did not finish");
    }
    let value = WAITER_VALUE.load(Ordering::Acquire);
    if value != SENTINEL {
        fail("joined reader lost the private COW sentinel");
    }
    println!("vfs-fault-token: cow ok value={value:#x}");
    let slow = match open_retry("pager:slow") {
        Ok(handle) => handle,
        Err(_) => fail("replace slow open"),
    };
    replacement_row(slow);
    child_row(&initfs, "mprotect");
    child_row(&initfs, "unmap");
    tlb_row(&initfs, stats);
    println!("vfs-fault-token: ok");
    0
}

/// Run a child that downgrades or removes the VMA while the joined read completion is held. The
/// held completion must be denied and the child must terminate with SIGSEGV (`-11`), never
/// install the source page.
fn child_row(initfs: &Initfs<'_>, mode: &str) {
    let child = match spawn_child(initfs, "/init", &["/init", mode]) {
        Ok(child) => child,
        Err(_) => fail("token child spawn"),
    };
    match proc_wait(child) {
        Ok(-11) => println!("vfs-fault-token: {mode} ok exit=-11"),
        _ => fail("token child exit"),
    }
}

/// Inject a TLB retirement failure on a cold pager mapping. The kernel must fail-stop the
/// faulting process instead of reporting success with a stale leaf. Afterwards the source page
/// must still be resident and unchanged: a fresh mapping may not need another PageIn, so the
/// frame was not released or reused by the failed completion.
fn tlb_row(initfs: &Initfs<'_>, stats: Handle) {
    let before = match query_stats(stats) {
        Ok(words) => words[NORMAL_IN],
        Err(_) => fail("tlb stats"),
    };
    let child = match spawn_child(initfs, "/init", &["/init", "tlb"]) {
        Ok(child) => child,
        Err(_) => fail("tlb child spawn"),
    };
    if proc_wait(child) != Ok(-11) {
        fail("tlb child exit");
    }
    let after = match query_stats(stats) {
        Ok(words) => words[NORMAL_IN],
        Err(_) => fail("tlb stats after"),
    };
    if after != before.saturating_add(1) {
        fail("tlb child pagein count");
    }
    let object = match open_retry("pager:tlb") {
        Ok(handle) => handle,
        Err(_) => fail("tlb object open"),
    };
    if map_fixed(object, TLB_VA, PAGE, prot::READ | prot::WRITE).is_err() {
        fail("tlb survive map");
    }
    // SAFETY: the mapping is the same resident pager page; the read must not re-fault the
    // object through the provider.
    let value = unsafe { read_word(TLB_VA) };
    let retained = match query_stats(stats) {
        Ok(words) => words[NORMAL_IN],
        Err(_) => fail("tlb stats retained"),
    };
    if value != 0 || retained != after {
        fail("tlb frame released or reused");
    }
    println!("vfs-fault-token: tlb ok exit=-11");
    println!(
        "vfs-fault-token: tlb retained value={value:#x} re_pagein={}",
        retained.saturating_sub(after)
    );
}

fn child_scenario(mode: &str) -> ! {
    if mode == "tlb" {
        let object = match open_retry("pager:tlb") {
            Ok(handle) => handle,
            Err(_) => child_exit(mode, 3),
        };
        if map_fixed(object, TLB_VA, PAGE, prot::READ | prot::WRITE).is_err() {
            child_exit(mode, 4);
        }
        // SAFETY: the mapping is the cold pager page whose completion flush is failed once.
        let value = unsafe { read_word(TLB_VA) };
        println!("vfs-fault-token: tlb child survived value={value:#x}");
        exit(1)
    }
    let path = if mode == "mprotect" {
        "pager:mprotect"
    } else {
        "pager:unmap"
    };
    let object = match open_retry(path) {
        Ok(handle) => handle,
        Err(error) => {
            println!("vfs-fault-token: {mode} open error={error:?}");
            exit(3)
        }
    };
    if map_fixed(object, PAGER_VA, PAGE, prot::READ | prot::WRITE).is_err() {
        child_exit(mode, 4);
    }
    let flag = match memobj_create(PAGE, 0) {
        Ok(handle) => handle,
        Err(_) => child_exit(mode, 5),
    };
    if map_fixed(flag, FLAG_VA, PAGE, prot::READ | prot::WRITE).is_err() {
        child_exit(mode, 6);
    }
    let held = match memobj_create(PAGE, 0) {
        Ok(handle) => handle,
        Err(_) => child_exit(mode, 7),
    };
    if map_fixed(held, HELD_VA, PAGE, prot::READ | prot::WRITE).is_err() {
        child_exit(mode, 8);
    }
    // SAFETY: both pages are present private anonymous pages in this process.
    unsafe {
        write_word(FLAG_VA, 0);
        write_word(HELD_VA, 0);
    }
    let owner = match thread::spawn(owner_read_thread, PAGER_VA, THREAD_STACK) {
        Ok(thread) => thread,
        Err(_) => child_exit(mode, 9),
    };
    let waiter = match thread::spawn(waiter_read_thread, PAGER_VA, THREAD_STACK) {
        Ok(thread) => thread,
        Err(_) => child_exit(mode, 10),
    };
    if !wait_held() {
        child_exit(mode, 11);
    }
    if mode == "mprotect" {
        if protect(PAGER_VA, PAGE, 0).is_err() {
            child_exit(mode, 12);
        }
    } else if unmap(PAGER_VA, PAGE).is_err() {
        child_exit(mode, 13);
    }
    // Release the held completion; the downgraded/removed VMA must deny it and kill this
    // process through the page-fault path. Reaching the joins is a green completion.
    // SAFETY: the flag page is a present private anonymous page.
    unsafe { write_word(FLAG_VA, 1) };
    let _ = owner.join();
    let _ = waiter.join();
    println!("vfs-fault-token: {mode} child survived");
    exit(1)
}

fn wait_held() -> bool {
    for _ in 0..RETRIES {
        // SAFETY: the held page is a present private anonymous page.
        if unsafe { read_word(HELD_VA) } & 0xffff_ffff != 0 {
            return true;
        }
        let _ = nanosleep(1_000_000);
    }
    false
}

fn child_exit(mode: &str, code: i32) -> ! {
    println!("vfs-fault-token: {mode} child setup exit={code}");
    exit(code)
}

fn protect(address: usize, len: usize, protection: u8) -> Result<(), raven_abi::errno::Errno> {
    result(unsafe {
        syscall6(
            Syscall::PROTECT as usize,
            Handle::SELF_PROC.0 as usize,
            address,
            len,
            usize::from(protection),
            0,
            0,
        )
    })
    .map(|_| ())
}

fn replacement_row(slow: Handle) {
    OWNER_VALUE.store(0, Ordering::Release);
    WAITER_VALUE.store(0, Ordering::Release);
    // SAFETY: the flag page is a present private anonymous page.
    unsafe { write_word(FLAG_VA, 0) };
    if unmap(PAGER_VA, PAGE).is_err() {
        fail("replace unmap old");
    }
    if map_fixed(slow, PAGER_VA, PAGE, prot::READ | prot::WRITE).is_err() {
        fail("replace slow map");
    }
    let owner = match thread::spawn(owner_read_thread, PAGER_VA, THREAD_STACK) {
        Ok(thread) => thread,
        Err(_) => fail("replace owner spawn"),
    };
    let waiter = match thread::spawn(waiter_read_thread, PAGER_VA, THREAD_STACK) {
        Ok(thread) => thread,
        Err(_) => fail("replace waiter spawn"),
    };
    let _ = nanosleep(10_000_000);
    if unmap(PAGER_VA, PAGE).is_err() {
        fail("replace unmap held");
    }
    let anonymous = match memobj_create(PAGE, 0) {
        Ok(handle) => handle,
        Err(_) => fail("replace anonymous"),
    };
    if map_fixed(anonymous, PAGER_VA, PAGE, prot::READ | prot::WRITE).is_err() {
        fail("replace anonymous map");
    }
    // SAFETY: the anonymous replacement page is present and private.
    unsafe { write_word(PAGER_VA, REPLACE_SENTINEL) };
    // SAFETY: the flag page is a present private anonymous page.
    unsafe { write_word(FLAG_VA, 1) };
    if owner.join().is_err() {
        fail("replace owner join");
    }
    if waiter.join().is_err() {
        fail("replace waiter join");
    }
    let value = WAITER_VALUE.load(Ordering::Acquire);
    if value != REPLACE_SENTINEL {
        fail("replaced view lost the new sentinel");
    }
    println!("vfs-fault-token: replace ok value={value:#x}");
}

fn owner_read_thread(address: usize) {
    println!("vfs-fault-token: owner read start");
    // SAFETY: the mapping is one present-or-faulting private page at the fixed test VA.
    let value = unsafe { read_word(address) };
    println!("vfs-fault-token: owner read done value={value:#x}");
    OWNER_VALUE.store(value, Ordering::Release);
}

fn waiter_read_thread(address: usize) {
    println!("vfs-fault-token: waiter read start");
    // SAFETY: the joined read faults while the owner PageIn is in flight; the kernel holds it
    // until the writer's COW flag is published.
    let value = unsafe { read_word(address) };
    println!("vfs-fault-token: waiter read done value={value:#x}");
    WAITER_VALUE.store(value, Ordering::Release);
}

fn write_thread(address: usize) {
    println!("vfs-fault-token: writer start");
    // SAFETY: the same private mapping; the store faults and must COW the pager source frame.
    unsafe { write_word(address, SENTINEL) };
    // SAFETY: the flag page is a present private anonymous page.
    unsafe { write_word(FLAG_VA, 1) };
    println!("vfs-fault-token: writer done");
    WRITE_DONE.store(1, Ordering::Release);
}

fn map_fixed(
    object: Handle,
    address: usize,
    len: usize,
    protection: usize,
) -> Result<(), raven_abi::errno::Errno> {
    let flags = map::pack(protection, map::FIXED);
    result(unsafe {
        syscall6(
            Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            object.0 as usize,
            0,
            address,
            len,
            flags,
        )
    })
    .map(|_| ())
}

fn query_stats(file: Handle) -> Result<[u64; STATS_WORDS], raven_abi::errno::Errno> {
    let mut buffer = [0u8; STATS_BYTES];
    let length = call(file, b"stats", Some(&mut buffer))?;
    if length != STATS_BYTES {
        return Err(raven_abi::errno::Errno::EIO);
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

fn open_retry(path: &str) -> Result<Handle, raven_abi::errno::Errno> {
    let mut attempt = 0usize;
    while attempt < RETRIES {
        match open(path, O_RDWR) {
            Ok(handle) => return Ok(handle),
            Err(raven_abi::errno::Errno::ENOENT) => {
                let _ = nanosleep(1_000_000);
                attempt = attempt.saturating_add(1);
            }
            Err(error) => return Err(error),
        }
    }
    Err(raven_abi::errno::Errno::ETIMEDOUT)
}

fn spawn_child(
    initfs: &Initfs<'_>,
    path: &str,
    args: &[&str],
) -> Result<Handle, raven_abi::errno::Errno> {
    let options = SpawnOptions { args, env: &[] };
    match spawn(initfs, path, &options) {
        Ok(child) => Ok(child),
        Err(raven_spawn::SpawnError::NotFound) => Err(raven_abi::errno::Errno::ENOENT),
        Err(raven_spawn::SpawnError::BadElf(_)) => Err(raven_abi::errno::Errno::ENOEXEC),
        Err(raven_spawn::SpawnError::TooLarge) => Err(raven_abi::errno::Errno::ENOMEM),
        Err(raven_spawn::SpawnError::Sys(error)) => Err(error),
        Err(_) => Err(raven_abi::errno::Errno::EIO),
    }
}

fn map_initfs_image() -> Result<&'static [u8], raven_abi::errno::Errno> {
    let page = result(unsafe {
        syscall6(
            Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            Handle::INITFS.0 as usize,
            0,
            0,
            PAGE,
            prot::READ,
        )
    })?;
    // SAFETY: the C7 initfs header puts total_size at byte 40 of the first page.
    let total = unsafe { ((page + 40) as *const u64).read_unaligned() as usize };
    let _ = result(unsafe {
        syscall3(
            Syscall::UNMAP as usize,
            Handle::SELF_PROC.0 as usize,
            page,
            PAGE,
        )
    });
    if total == 0 || !total.is_multiple_of(PAGE) {
        return Err(raven_abi::errno::Errno::EINVAL);
    }
    let base = result(unsafe {
        syscall6(
            Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            Handle::INITFS.0 as usize,
            0,
            INITFS_BASE,
            total,
            map::pack(prot::READ, map::FIXED),
        )
    })?;
    // SAFETY: the verified initfs image is mapped read-only for the process lifetime.
    Ok(unsafe { core::slice::from_raw_parts(base as *const u8, total) })
}
