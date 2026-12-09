// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S935 residual small-path guest fixture.
//!
//! One boot exercises the three kernel paths and the initfs consumer boundary:
//! a private futex wait/wake, rightless datagrams on a duplex pair, a bounded event batch and a
//! metadata-only initfs view followed by one verified payload subrange. The kernel prints
//! `s935-event:` and `s935-duplex:` rows on the same boot; this program prints the functional
//! rows and fails on a wrong result.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Raw duplex/event syscalls; every block documents its contract.

use core::mem::size_of;
use core::sync::atomic::{AtomicU32, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, prot};
use raven_rt::entry;
use raven_rt::event::{EventQueue, EvqEvent, SIGNALED, event_create, event_signal};
use raven_rt::println;
use raven_rt::sys::{futex_wait, futex_wake, syscall6};

entry!(main);

/// Raw `duplex_pair(out: *mut [u32; 2], flags: u32) -> 0`.
const DUPLEX_PAIR: usize = 0x110;
/// Raw `duplex_sendmsg(handle: u32, msg: *mut DuplexMessage) -> bytes`.
const DUPLEX_SENDMSG: usize = 0x112;
/// Raw `duplex_recvmsg(handle: u32, msg: *mut DuplexMessage) -> bytes`.
const DUPLEX_RECVMSG: usize = 0x113;
/// `duplex_pair` diagnostic: run one collection pass, then write the ownership counters.
const DUPLEX_COLLECT: u32 = 0x4000_0000;
/// Duplex pair mode: message-preserving datagrams.
const DUPLEX_DATAGRAM: u32 = 1;
/// Event records requested in one bounded wait.
const READY_RECORDS: usize = 8;
/// Datagram payload length on the inline path.
const DATAGRAM_BYTES: usize = 32;
/// Datagrams sent on the rightless path.
const DATAGRAMS: usize = 3;
/// A wait that must deliver.
const WAIT_NS: u64 = 500_000_000;

static FUTEX_WORD: AtomicU32 = AtomicU32::new(0);

/// User-visible duplex message header.
#[repr(C)]
struct Message {
    data: u64,
    data_len: u64,
    control: u64,
    control_len: u64,
    flags: u32,
    handle_count: u32,
}

fn fail(message: &str) -> ! {
    println!("s935: failed {message}");
    raven_rt::sys::exit(1)
}

fn sys6(number: usize, a0: usize, a1: usize, a2: usize, a3: usize, a4: usize, a5: usize) -> isize {
    // SAFETY: scalar syscall arguments; the kernel validates every pointer and value.
    unsafe { syscall6(number, a0, a1, a2, a3, a4, a5) }
}

fn pair(flags: u32) -> (Handle, Handle) {
    let mut handles = [0u32; 2];
    let result = sys6(
        DUPLEX_PAIR,
        handles.as_mut_ptr() as usize,
        flags as usize,
        0,
        0,
        0,
        0,
    );
    if let Err(error) = Errno::from_ret(result) {
        println!("s935: duplex_pair failed {:?}", error);
        raven_rt::sys::exit(1);
    }
    (Handle(handles[0]), Handle(handles[1]))
}

fn message(data: &mut [u8]) -> Message {
    Message {
        data: data.as_mut_ptr() as usize as u64,
        data_len: data.len() as u64,
        control: 0,
        control_len: 0,
        flags: 0,
        handle_count: 0,
    }
}

fn send(endpoint: Handle, data: &mut [u8]) -> usize {
    let mut header = message(data);
    let result = sys6(
        DUPLEX_SENDMSG,
        endpoint.0 as usize,
        (&mut header as *mut Message) as usize,
        0,
        0,
        0,
        0,
    );
    match Errno::from_ret(result) {
        Ok(count) => count,
        Err(error) => fail_dynamic("datagram send", error),
    }
}

fn receive(endpoint: Handle, data: &mut [u8]) -> usize {
    let mut header = message(data);
    let result = sys6(
        DUPLEX_RECVMSG,
        endpoint.0 as usize,
        (&mut header as *mut Message) as usize,
        0,
        0,
        0,
        0,
    );
    match Errno::from_ret(result) {
        Ok(count) => count,
        Err(error) => fail_dynamic("datagram recv", error),
    }
}

fn fail_dynamic(step: &str, error: Errno) -> ! {
    println!("s935: {} failed {:?}", step, error);
    raven_rt::sys::exit(1)
}

/// R02a: a private futex wait and wake complete.
fn futex_row() {
    FUTEX_WORD.store(0, Ordering::SeqCst);
    let waited = futex_wait(&FUTEX_WORD, 0, Some(5_000_000));
    if waited != Err(Errno::ETIMEDOUT) {
        fail("futex timeout");
    }
    FUTEX_WORD.store(1, Ordering::SeqCst);
    if futex_wake(&FUTEX_WORD, 1) != Ok(0) {
        fail("futex wake");
    }
    println!("s935: futex ok");
}

/// R02b: rightless datagrams move inline and deliver their bytes.
fn datagram_row() {
    let (left, right) = pair(DUPLEX_DATAGRAM);
    for index in 0..DATAGRAMS {
        let mut payload = [0u8; DATAGRAM_BYTES];
        for (offset, byte) in payload.iter_mut().enumerate() {
            *byte = u8::try_from(index).unwrap_or(0).wrapping_add(offset as u8);
        }
        let sent = send(left, &mut payload);
        if sent != DATAGRAM_BYTES {
            fail("datagram send length");
        }
    }
    for index in 0..DATAGRAMS {
        let mut buffer = [0u8; DATAGRAM_BYTES];
        let received = receive(right, &mut buffer);
        if received != DATAGRAM_BYTES {
            fail("datagram recv length");
        }
        for (offset, byte) in buffer.iter().enumerate() {
            let expected = u8::try_from(index)
                .unwrap_or(0)
                .wrapping_add(offset as u8);
            if *byte != expected {
                fail("datagram payload");
            }
        }
    }
    let _ = raven_rt::handle_close(left);
    let _ = raven_rt::handle_close(right);
    // Run one collection pass; the kernel prints the S935 datagram counters. The diagnostic
    // writes the ownership counters, not handles, into the caller buffer.
    let mut counters = [0u64; 4];
    let result = sys6(
        DUPLEX_PAIR,
        counters.as_mut_ptr() as usize,
        DUPLEX_COLLECT as usize,
        0,
        0,
        0,
        0,
    );
    if let Err(error) = Errno::from_ret(result) {
        fail_dynamic("duplex collect", error);
    }
    println!("s935: datagram ok");
}

/// R02c: one bounded wait delivers a whole ready batch.
fn event_row() {
    let queue = match EventQueue::create() {
        Ok(queue) => queue,
        Err(error) => fail_dynamic("event queue", error),
    };
    for index in 0..READY_RECORDS {
        let source = match event_create() {
            Ok(source) => source,
            Err(error) => fail_dynamic("event create", error),
        };
        let cookie = 0x9350_0000u64.saturating_add(index as u64);
        if let Err(error) = queue.add(source, SIGNALED, cookie) {
            fail_dynamic("event add", error);
        }
        if let Err(error) = event_signal(source, index as u64) {
            fail_dynamic("event signal", error);
        }
    }
    let mut records = [EvqEvent::default(); READY_RECORDS];
    let delivered = match queue.wait(&mut records, WAIT_NS) {
        Ok(count) => count,
        Err(error) => fail_dynamic("event wait", error),
    };
    if delivered != READY_RECORDS {
        fail("event batch count");
    }
    for (index, record) in records.iter().enumerate() {
        let expected = 0x9350_0000u64.saturating_add(index as u64);
        if record.cookie != expected || record.events & SIGNALED == 0 {
            fail("event batch record");
        }
    }
    println!("s935: event ok records={}", delivered);
}

/// R02d: the metadata view locates a verified payload subrange without the full archive.
fn initfs_row() {
    let metadata = match raven_rt::sys::map_initfs_metadata() {
        Ok(metadata) => metadata,
        Err(error) => fail_dynamic("initfs metadata", error),
    };
    let entry = match metadata.find_metadata("/init") {
        Some(entry) => entry,
        None => fail("initfs /init metadata"),
    };
    let entries = metadata.entries_metadata().count();
    let total = metadata.total_len();
    if total <= entry.data_len {
        fail("initfs full archive size");
    }
    let offset = match usize::try_from(entry.data_offset) {
        Ok(offset) => offset,
        Err(_) => fail("initfs offset"),
    };
    let length = match usize::try_from(entry.data_len) {
        Ok(length) => length,
        Err(_) => fail("initfs length"),
    };
    let magic = raven_rt::sys::with_initfs_subrange(offset, length, prot::READ, |image| {
        image.get(..4) == Some(b"\x7fELF")
    });
    match magic {
        Ok(true) => {}
        Ok(false) => fail("initfs payload magic"),
        Err(error) => fail_dynamic("initfs subrange", error),
    }
    println!(
        "s935: initfs ok entries={} total={} file_bytes={}",
        entries, total, entry.data_len
    );
}

fn main(_args: raven_rt::Args) -> i32 {
    let _ = size_of::<Message>();
    futex_row();
    datagram_row();
    event_row();
    initfs_row();
    println!("s935: ok");
    0
}
