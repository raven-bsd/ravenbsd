// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S930 pager sync-batch controller: dirties an eight-page range that also has writable aliases
//! outside the requested VA range, then requires one bounded collect/flush batch and the recorded
//! backend call counters for `MS_SYNC`, `MS_ASYNC` and unmap.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, map, prot};
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_rt::sys::syscall3;
use raven_rt::sys::syscall6;
use raven_s930_pager::{
    MS_ASYNC, MS_SYNC, O_RDWR, PAGE, call, fail, handle_close, map_object, msync, nanosleep, open,
    proc_wait, unmap, write_word,
};

entry!(main);

const INITFS_BASE: usize = 0x1000_0000;
const RETRIES: usize = 2000;
const PAGES: usize = 8;
const STATS_WORDS: usize = 4;
const STATS_BYTES: usize = STATS_WORDS * 8;
const WORD_BASE: u64 = 0x9300_0000_0000_0000;
const WORD_ALIAS: u64 = 0xaaaa_bbbb_cccc_dddd;
const WORD_UNMAP: u64 = 0x1111_2222_3333_4444;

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
    let initfs_len = image.len();
    if unmap(INITFS_BASE, initfs_len).is_err() {
        fail("initfs unmap");
    }
    let stats = match open_retry("pager:stats") {
        Ok(handle) => handle,
        Err(_) => fail("server register"),
    };
    let object = match open_retry("pager:obj") {
        Ok(handle) => handle,
        Err(_) => fail("object open"),
    };
    let primary = match map_object(object, 0, PAGES * PAGE, prot::READ | prot::WRITE, true) {
        Ok(address) => address,
        Err(_) => fail("primary map"),
    };

    for page in 0..PAGES {
        // SAFETY: `primary` is a live writable mapping of at least `PAGES` pages.
        unsafe {
            write_word(primary + page * PAGE, word(page));
        }
    }

    // Both aliases are outside the range handed to msync below and share its object pages. They
    // are mapped after the pages are resident so the first sync revokes real writable PTEs.
    let alias0 = match map_object(object, 0, PAGE, prot::READ | prot::WRITE, true) {
        Ok(address) => address,
        Err(_) => fail("alias 0 map"),
    };
    let alias3 = match map_object(object, 3 * PAGE, PAGE, prot::READ | prot::WRITE, true) {
        Ok(address) => address,
        Err(_) => fail("alias 3 map"),
    };

    if msync(primary, PAGES * PAGE, MS_SYNC).is_err() {
        fail("sync writeback");
    }
    let counters = match check_stats(stats, PAGES as u64, 1, word(0), word(PAGES - 1), "sync") {
        Ok(counters) => counters,
        Err(_) => fail("sync counters"),
    };
    println!(
        "s930: sync mode=sync calls={} batches={} first={:#x} last={:#x}",
        counters[0], counters[1], counters[2], counters[3]
    );

    // The alias outside the synced VA range was revoked; a store through it must fault, mark
    // the page dirty and be written back by the next asynchronous sync.
    // SAFETY: `alias3` is a live writable one-page mapping of object page 3.
    unsafe {
        write_word(alias3, WORD_ALIAS);
    }
    if msync(primary, PAGES * PAGE, MS_ASYNC).is_err() {
        fail("async writeback");
    }
    let counters = match check_stats(stats, PAGES as u64 + 1, 2, word(0), WORD_ALIAS, "async") {
        Ok(counters) => counters,
        Err(_) => fail("async counters"),
    };
    println!(
        "s930: sync mode=async calls={} batches={} first={:#x} last={:#x}",
        counters[0], counters[1], counters[2], counters[3]
    );

    // A dirty alias outside the unmapped range must be revoked and written back by the unmap
    // batch, with the surviving alias confirmed before the call returns.
    // SAFETY: `alias0` is a live writable one-page mapping of object page 0.
    unsafe {
        write_word(alias0, WORD_UNMAP);
    }
    if unmap(primary, PAGES * PAGE).is_err() {
        fail("primary unmap");
    }
    let counters = match check_stats(stats, PAGES as u64 + 2, 3, word(0), WORD_UNMAP, "unmap") {
        Ok(counters) => counters,
        Err(_) => fail("unmap counters"),
    };
    println!(
        "s930: unmap calls={} batches={} first={:#x} last={:#x}",
        counters[0], counters[1], counters[2], counters[3]
    );

    if unmap(alias0, PAGE).is_err() || unmap(alias3, PAGE).is_err() {
        fail("alias unmap");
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
    // The process teardown publishes the scheme removal; wait for it within the same bounded
    // retry budget instead of racing the last-close notification. Any open error means the
    // scheme did not serve the lookup; only a successful open proves it is still registered.
    let mut attempt = 0usize;
    loop {
        match open("pager:stats", O_RDWR) {
            Ok(handle) => {
                let _ = handle_close(handle);
            }
            Err(_) => break,
        }
        if attempt >= RETRIES {
            fail("pager still registered");
        }
        let _ = nanosleep(1_000_000);
        attempt = attempt.saturating_add(1);
    }
    println!("s930: ok");
    0
}

fn word(page: usize) -> u64 {
    WORD_BASE | page as u64
}

fn check_stats(
    stats: Handle,
    calls: u64,
    batches: u64,
    first: u64,
    last: u64,
    label: &str,
) -> Result<[u64; STATS_WORDS], Errno> {
    let counters = query_stats(stats)?;
    if counters[0] != calls || counters[1] != batches || counters[2] != first || counters[3] != last
    {
        fail(label);
    }
    Ok(counters)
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
    let page = raven_s930_pager::result(unsafe {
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
    let _ = raven_s930_pager::result(unsafe {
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
    let base = raven_s930_pager::result(unsafe {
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
