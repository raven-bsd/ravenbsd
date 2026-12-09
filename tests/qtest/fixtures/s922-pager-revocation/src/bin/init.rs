// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S922 pager write-revocation controller: two aliases of one pager page. A sync of the first
//! alias must revoke the second alias outside the requested range, a store through it must be
//! seen by the next sync, an unmap of the first alias must revoke the surviving alias, and the
//! later sync must reach the backend.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, map, prot};
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_rt::sys::syscall6;
use raven_rt::sys::syscall3;
use raven_s922_pager::{
    MS_SYNC, O_RDWR, PAGE, call, fail, handle_close, map_object, msync, nanosleep,
    open, proc_wait, unmap, write_word,
};

entry!(main);

const INITFS_BASE: usize = 0x1000_0000;
const RETRIES: usize = 2000;
const STATS_WORDS: usize = 3;
const STATS_BYTES: usize = STATS_WORDS * 8;
const WORD1: u64 = 0x1111_2222_3333_4444;
const WORD2: u64 = 0x5555_6666_7777_8888;
const WORD3: u64 = 0x9999_aaaa_bbbb_cccc;
const WORD4: u64 = 0xdddd_eeee_ffff_0000;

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
    let object = match open_retry("pager:obj") {
        Ok(handle) => handle,
        Err(_) => fail("object open"),
    };
    let alias_a = match map_object(object, 0, PAGE, prot::READ | prot::WRITE, true) {
        Ok(address) => address,
        Err(_) => fail("alias a map"),
    };
    let alias_b = match map_object(object, 0, PAGE, prot::READ | prot::WRITE, true) {
        Ok(address) => address,
        Err(_) => fail("alias b map"),
    };
    // SAFETY: `alias_a` is a live one-page writable shared mapping.
    unsafe {
        write_word(alias_a, WORD1);
    }
    if msync(alias_a, PAGE, MS_SYNC).is_err() {
        fail("first sync");
    }
    check_stats(stats, 1, WORD1);

    // The first sync revoked the alias outside its requested range. The store through that alias
    // must fault, mark the page dirty and be seen by the next sync of the first alias.
    // SAFETY: `alias_b` is a live one-page writable shared mapping.
    unsafe {
        write_word(alias_b, WORD2);
    }
    if msync(alias_a, PAGE, MS_SYNC).is_err() {
        fail("alias sync");
    }
    check_stats(stats, 2, WORD2);

    // Unmap one alias while the surviving alias holds the dirty bytes; the pager-alias flush
    // revokes the survivor and the writeback reaches the backend.
    // SAFETY: `alias_b` is a live one-page writable shared mapping.
    unsafe {
        write_word(alias_b, WORD3);
    }
    if unmap(alias_a, PAGE).is_err() {
        fail("alias unmap");
    }
    check_stats(stats, 3, WORD3);

    // The surviving alias was revoked by the unmap; a later store and sync must still work.
    // SAFETY: `alias_b` is a live one-page writable shared mapping.
    unsafe {
        write_word(alias_b, WORD4);
    }
    if msync(alias_b, PAGE, MS_SYNC).is_err() {
        fail("retry sync");
    }
    check_stats(stats, 4, WORD4);

    println!("s922: pageout=4 word={:#x} ok", WORD4);
    if unmap(alias_b, PAGE).is_err() {
        fail("alias b unmap");
    }
    if call(stats, b"stop", None).is_err() {
        fail("server stop");
    }
    if handle_close(object).is_err() || handle_close(stats).is_err() {
        fail("handle close");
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
    println!("s922: ok");
    0
}

fn check_stats(stats: Handle, page_out: u64, word: u64) {
    let counters = match query_stats(stats) {
        Ok(counters) => counters,
        Err(_) => fail("stats read"),
    };
    if counters[0] != page_out || counters[2] != word {
        fail("writeback not observed");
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
    let page = raven_s922_pager::result(unsafe {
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
    let _ = raven_s922_pager::result(unsafe {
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
    let base = raven_s922_pager::result(unsafe {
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
