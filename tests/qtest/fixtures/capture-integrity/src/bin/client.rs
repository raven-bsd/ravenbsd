// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S788 capture-integrity hostile client: exact-range canaries, no-disclosure output,
//! short/zero/error/oversize copy-back, unmap/frame reuse/protect, death and exec.

#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_abi::types::prot;
use raven_capture_integrity::{
    O_RDWR, PAGE, all_equal, call, fill, handle_close, map_anonymous, map_initfs_image, nanosleep,
    pattern_fill, pattern_matches, protect, read, thread_create, thread_exit, unmap, write,
};
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::println;

entry!(main);

/// The byte-range matrix: unaligned starts and short/page/long lengths.
const CASES: [(usize, usize); 20] = [
    (0, 1),
    (0, 63),
    (0, 4095),
    (0, 4096),
    (0, 4097),
    (1, 1),
    (1, 63),
    (1, 4095),
    (1, 4096),
    (1, 4097),
    (63, 1),
    (63, 63),
    (63, 4095),
    (63, 4096),
    (63, 4097),
    (4095, 1),
    (4095, 63),
    (4095, 4095),
    (4095, 4096),
    (4095, 4097),
];

const STACK: usize = 16 * 1024;
/// The S32-sized 1 MiB reuse row.
const BIG: usize = 1024 * 1024;

static WORK_ADDR: AtomicUsize = AtomicUsize::new(0);
static WORK_LEN: AtomicUsize = AtomicUsize::new(0);
static BARRIER_ACK: AtomicUsize = AtomicUsize::new(0);
static BARRIER_GO: AtomicUsize = AtomicUsize::new(0);
static WORK_NEW: AtomicUsize = AtomicUsize::new(0);
static WORK_RESULT: AtomicU32 = AtomicU32::new(0);
static MAIN_DONE: AtomicU32 = AtomicU32::new(0);

fn pages_for(offset: usize, len: usize) -> usize {
    (offset.saturating_add(len).saturating_add(PAGE - 1)) / PAGE
}

fn slice_of(address: *mut u8, len: usize) -> &'static mut [u8] {
    // SAFETY: the caller checked that `address..address + len` is a live mapping.
    unsafe { core::slice::from_raw_parts_mut(address, len) }
}

fn slice_ref(address: *const u8, len: usize) -> &'static [u8] {
    // SAFETY: the caller checked that `address..address + len` is a live mapping.
    unsafe { core::slice::from_raw_parts(address, len) }
}

fn fail(line: &str) -> i32 {
    println!("ci: {}", line);
    1
}

fn run_input(handle: Handle) -> bool {
    for &(offset, len) in &CASES {
        let pages = pages_for(offset, len);
        let buffer = match map_anonymous(pages * PAGE) {
            Ok(buffer) => buffer,
            Err(_) => return false,
        };
        // SAFETY: `buffer` is a writable private mapping of `pages` pages.
        unsafe {
            fill(buffer as usize, pages * PAGE, 0xaa);
            pattern_fill(buffer as usize + offset, len, 0x5a);
        }
        let slice = slice_ref(unsafe { buffer.add(offset) }, len);
        if write(handle, slice) != Ok(len) {
            let _ = unmap(buffer as usize, pages * PAGE);
            return false;
        }
        // Input is a snapshot: the client buffer must be untouched, including the canaries.
        let untouched = unsafe {
            all_equal(buffer as usize, offset, 0xaa)
                && all_equal(
                    buffer as usize + offset + len,
                    pages * PAGE - offset - len,
                    0xaa,
                )
                && pattern_matches(buffer as usize + offset, len, 0x5a)
        };
        let _ = unmap(buffer as usize, pages * PAGE);
        if !untouched {
            return false;
        }
    }
    true
}

fn run_output(handle: Handle) -> bool {
    for &(offset, len) in &CASES {
        let pages = pages_for(offset, len);
        let buffer = match map_anonymous(pages * PAGE) {
            Ok(buffer) => buffer,
            Err(_) => return false,
        };
        // SAFETY: `buffer` is a writable private mapping of `pages` pages.
        unsafe { fill(buffer as usize, pages * PAGE, 0xaa) };
        if read(handle, slice_of(unsafe { buffer.add(offset) }, len)) != Ok(len) {
            let _ = unmap(buffer as usize, pages * PAGE);
            return false;
        }
        let ok = unsafe {
            all_equal(buffer as usize, offset, 0xaa)
                && all_equal(
                    buffer as usize + offset + len,
                    pages * PAGE - offset - len,
                    0xaa,
                )
                && all_equal(buffer as usize + offset, len, 0x5a)
        };
        let _ = unmap(buffer as usize, pages * PAGE);
        if !ok {
            return false;
        }
    }
    true
}

fn run_short(handle: Handle) -> bool {
    for &(offset, len) in &CASES {
        let pages = pages_for(offset, len);
        let buffer = match map_anonymous(pages * PAGE) {
            Ok(buffer) => buffer,
            Err(_) => return false,
        };
        // SAFETY: `buffer` is a writable private mapping of `pages` pages.
        unsafe { fill(buffer as usize, pages * PAGE, 0xaa) };
        let short = if len > 1 { len / 2 } else { 0 };
        if read(handle, slice_of(unsafe { buffer.add(offset) }, len)) != Ok(short) {
            let _ = unmap(buffer as usize, pages * PAGE);
            return false;
        }
        let ok = unsafe {
            all_equal(buffer as usize, offset, 0xaa)
                && all_equal(
                    buffer as usize + offset + len,
                    pages * PAGE - offset - len,
                    0xaa,
                )
                && all_equal(buffer as usize + offset, short, 0xa5)
                && all_equal(buffer as usize + offset + short, len - short, 0xaa)
        };
        let _ = unmap(buffer as usize, pages * PAGE);
        if !ok {
            return false;
        }
    }
    true
}

fn run_unchanged(handle: Handle, expect_error: Option<Errno>) -> bool {
    for &(offset, len) in &CASES {
        let pages = pages_for(offset, len);
        let buffer = match map_anonymous(pages * PAGE) {
            Ok(buffer) => buffer,
            Err(_) => return false,
        };
        // SAFETY: `buffer` is a writable private mapping of `pages` pages.
        unsafe { fill(buffer as usize, pages * PAGE, 0xaa) };
        let result = read(handle, slice_of(unsafe { buffer.add(offset) }, len));
        let outcome = match expect_error {
            Some(error) => result == Err(error),
            None => result == Ok(0),
        };
        // SAFETY: `buffer` is still the private mapping.
        let unchanged = unsafe { all_equal(buffer as usize, pages * PAGE, 0xaa) };
        let _ = unmap(buffer as usize, pages * PAGE);
        if !outcome || !unchanged {
            return false;
        }
    }
    true
}

fn run_call(handle: Handle) -> bool {
    let request = match map_anonymous(PAGE) {
        Ok(buffer) => buffer,
        Err(_) => return false,
    };
    let response = match map_anonymous(PAGE) {
        Ok(buffer) => buffer,
        Err(_) => {
            let _ = unmap(request as usize, PAGE);
            return false;
        }
    };
    // SAFETY: both are private page mappings.
    unsafe {
        pattern_fill(request as usize, 64, 0x5a);
        fill(response as usize, PAGE, 0xaa);
    }
    let result = call(handle, slice_ref(request, 64), Some(slice_of(response, 64)));
    let ok = result == Ok(64)
        && unsafe {
            pattern_matches(response as usize, 64, 0x5a)
                && all_equal(response as usize + 64, PAGE - 64, 0xaa)
        };
    let _ = unmap(request as usize, PAGE);
    let _ = unmap(response as usize, PAGE);
    ok
}

fn start_worker(entry: extern "C" fn(usize) -> !, address: usize) -> bool {
    let stack = match map_anonymous(STACK) {
        Ok(stack) => stack,
        Err(_) => return false,
    };
    WORK_ADDR.store(address, Ordering::Release);
    MAIN_DONE.store(0, Ordering::Release);
    WORK_RESULT.store(0, Ordering::Release);
    match thread_create(entry as usize, stack as usize + STACK, 0) {
        Ok(thread) => {
            let _ = handle_close(thread);
            true
        }
        Err(_) => false,
    }
}

fn wait_worker() -> u32 {
    let mut tries = 0usize;
    while WORK_RESULT.load(Ordering::Acquire) == 0 && tries < 4000 {
        let _ = nanosleep(1_000_000);
        tries = tries.saturating_add(1);
    }
    WORK_RESULT.load(Ordering::Acquire)
}

fn wait_main() {
    let mut tries = 0usize;
    while MAIN_DONE.load(Ordering::Acquire) == 0 && tries < 8000 {
        let _ = nanosleep(1_000_000);
        tries = tries.saturating_add(1);
    }
}

/// Unmap the client frame while the request is in flight and remap the address with 0xaa.
extern "C" fn unmap_worker(_arg: usize) -> ! {
    let _ = nanosleep(30_000_000);
    let len = WORK_LEN.load(Ordering::Acquire);
    let old = WORK_ADDR.load(Ordering::Acquire);
    if unmap(old, len).is_err() {
        WORK_RESULT.store(2, Ordering::Release);
        thread_exit(0);
    }
    let new = match map_anonymous(len) {
        Ok(buffer) => buffer as usize,
        Err(_) => {
            WORK_RESULT.store(3, Ordering::Release);
            thread_exit(0);
        }
    };
    WORK_NEW.store(new, Ordering::Release);
    // SAFETY: `new` is a fresh private mapping.
    unsafe { fill(new, len, 0xaa) };
    wait_main();
    // The capture's copy-back must not have written into the replacement mapping.
    // SAFETY: `new` is still the private mapping.
    let intact = unsafe { all_equal(new, len, 0xaa) };
    let _ = unmap(new, len);
    WORK_RESULT.store(if intact { 1 } else { 4 }, Ordering::Release);
    thread_exit(0)
}

/// Remove WRITE from the client page while the request is in flight.
extern "C" fn protect_worker(_arg: usize) -> ! {
    let _ = nanosleep(30_000_000);
    let len = WORK_LEN.load(Ordering::Acquire);
    let address = WORK_ADDR.load(Ordering::Acquire);
    if protect(address, len, prot::READ as usize).is_err() {
        WORK_RESULT.store(2, Ordering::Release);
        thread_exit(0);
    }
    WORK_RESULT.store(1, Ordering::Release);
    wait_main();
    let _ = protect(address, len, (prot::READ | prot::WRITE) as usize);
    thread_exit(0)
}

extern "C" fn barrier_worker(_arg: usize) -> ! {
    let ack = Handle(BARRIER_ACK.load(Ordering::Acquire) as u32);
    let go = Handle(BARRIER_GO.load(Ordering::Acquire) as u32);
    let mut response = [0u8; 1];
    let mut tries = 0usize;
    while tries < 4000 {
        if call(ack, b"ready", Some(&mut response)) == Ok(1) && response[0] == 1 {
            break;
        }
        let _ = nanosleep(1_000_000);
        tries = tries.saturating_add(1);
    }
    if tries >= 4000 {
        WORK_RESULT.store(2, Ordering::Release);
        thread_exit(0);
    }
    let len = WORK_LEN.load(Ordering::Acquire);
    let old = WORK_ADDR.load(Ordering::Acquire);
    if unmap(old, len).is_err() {
        WORK_RESULT.store(3, Ordering::Release);
        thread_exit(0);
    }
    let new = match map_anonymous(len) {
        Ok(buffer) => buffer as usize,
        Err(_) => {
            WORK_RESULT.store(5, Ordering::Release);
            thread_exit(0);
        }
    };
    WORK_NEW.store(new, Ordering::Release);
    // SAFETY: `new` is a fresh private mapping.
    unsafe { fill(new, len, 0xaa) };
    let _ = call(go, b"go", None);
    wait_main();
    // The server fills only after the go, and the original mapping is gone.
    // SAFETY: `new` is still the private mapping.
    let intact = unsafe { all_equal(new, len, 0xaa) };
    let _ = unmap(new, len);
    WORK_RESULT.store(if intact { 1 } else { 4 }, Ordering::Release);
    thread_exit(0)
}

fn run_barrier_read() -> bool {
    let barrier = match raven_capture_integrity::open("ci:barrier", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => return false,
    };
    let ack = match raven_capture_integrity::open("ci:ack", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => return false,
    };
    let go = match raven_capture_integrity::open("ci:go", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => return false,
    };
    BARRIER_ACK.store(ack.0 as usize, Ordering::Release);
    BARRIER_GO.store(go.0 as usize, Ordering::Release);
    let len = BIG;
    WORK_LEN.store(len, Ordering::Release);
    let buffer = match map_anonymous(len) {
        Ok(buffer) => buffer,
        Err(_) => return false,
    };
    // SAFETY: `buffer` is a private 1 MiB mapping.
    unsafe { fill(buffer as usize, len, 0xaa) };
    if !start_worker(barrier_worker, buffer as usize) {
        return false;
    }
    let result = read(barrier, slice_of(buffer, len));
    MAIN_DONE.store(1, Ordering::Release);
    let worker = wait_worker();
    println!("ci: barrier-read result={:?} worker={}", result, worker);
    result == Ok(len) && worker == 1
}

fn run_unmap_write(handle: Handle) -> bool {
    let len = BIG;
    WORK_LEN.store(len, Ordering::Release);
    let buffer = match map_anonymous(len) {
        Ok(buffer) => buffer,
        Err(_) => return false,
    };
    // SAFETY: `buffer` is a private 1 MiB mapping.
    unsafe { pattern_fill(buffer as usize, len, 0x5a) };
    if !start_worker(unmap_worker, buffer as usize) {
        return false;
    }
    let result = write(handle, slice_ref(buffer, len));
    MAIN_DONE.store(1, Ordering::Release);
    result == Ok(len) && wait_worker() == 1
}

fn run_protect_read(handle: Handle) -> bool {
    WORK_LEN.store(PAGE, Ordering::Release);
    let buffer = match map_anonymous(PAGE) {
        Ok(buffer) => buffer,
        Err(_) => return false,
    };
    // SAFETY: `buffer` is a private page.
    unsafe { fill(buffer as usize, PAGE, 0xaa) };
    if !start_worker(protect_worker, buffer as usize) {
        return false;
    }
    // The read creates the capture while the page is still writable; the worker removes
    // WRITE 30 ms later, so the copy-back must skip the page.
    let result = read(handle, slice_of(buffer, PAGE));
    MAIN_DONE.store(1, Ordering::Release);
    let worker = wait_worker();
    // SAFETY: the worker restored the writable mapping before returning.
    let intact = unsafe { all_equal(buffer as usize, PAGE, 0xaa) };
    result == Ok(PAGE) && worker == 1 && intact
}

static EXEC_ADDR: AtomicUsize = AtomicUsize::new(0);
static EXEC_RESULT: AtomicU32 = AtomicU32::new(0);

extern "C" fn exec_reader(_arg: usize) -> ! {
    let address = EXEC_ADDR.load(Ordering::Acquire);
    let file = match raven_capture_integrity::open("ci:delay-read", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => {
            EXEC_RESULT.store(2, Ordering::Release);
            thread_exit(1);
        }
    };
    let result = read(file, slice_of(address as *mut u8, PAGE));
    // The exec is refused (single-threaded exec), so the copy-back is allowed and delivers 0x55.
    let ok = result == Ok(PAGE)
        // SAFETY: the main thread's mapping is unchanged because the exec was refused.
        && unsafe { all_equal(address, PAGE, 0x55) };
    EXEC_RESULT.store(if ok { 1 } else { 3 }, Ordering::Release);
    thread_exit(0)
}

fn run_exec() -> bool {
    let buffer = match map_anonymous(PAGE) {
        Ok(buffer) => buffer,
        Err(_) => return false,
    };
    EXEC_ADDR.store(buffer as usize, Ordering::Release);
    let stack = match map_anonymous(STACK) {
        Ok(stack) => stack,
        Err(_) => return false,
    };
    match thread_create(exec_reader as *const () as usize, stack as usize + STACK, 0) {
        Ok(thread) => {
            let _ = handle_close(thread);
        }
        Err(_) => return false,
    }
    let image = match map_initfs_image() {
        Ok(image) => image,
        Err(_) => {
            println!("ci: exec initfs map failed");
            return false;
        }
    };
    let initfs = match Initfs::parse(image) {
        Ok(initfs) => initfs,
        Err(_) => {
            println!("ci: exec initfs parse failed");
            return false;
        }
    };
    let target = match initfs.get("/exec-target") {
        Some(entry) => entry,
        None => {
            println!("ci: exec target missing");
            return false;
        }
    };
    let _ = nanosleep(30_000_000);
    // The read is in flight. Raven refuses exec while another thread runs (single-threaded
    // exec), so the capture must complete normally and the address space must be untouched.
    let refused = matches!(
        raven_rt::exec::exec_image(target.data, b"/exec-target", &[], &[], &[]),
        Err(Errno::EBUSY)
    );
    let mut tries = 0usize;
    while EXEC_RESULT.load(Ordering::Acquire) == 0 && tries < 4000 {
        let _ = nanosleep(1_000_000);
        tries = tries.saturating_add(1);
    }
    refused && EXEC_RESULT.load(Ordering::Acquire) == 1
}

fn victim() -> i32 {
    let file = match raven_capture_integrity::open("ci:hold", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => return fail("victim open failed"),
    };
    let buffer = match map_anonymous(PAGE) {
        Ok(buffer) => buffer,
        Err(_) => return fail("victim buffer failed"),
    };
    let _ = read(file, slice_of(buffer, PAGE));
    0
}

fn cancel() -> i32 {
    let file = match raven_capture_integrity::open("ci:pause", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => return fail("cancel open failed"),
    };
    if call(file, b"pause", None).is_err() {
        return fail("cancel pause failed");
    }
    let _ = handle_close(file);
    0
}

fn main(args: raven_rt::Args) -> i32 {
    match args.get(1).unwrap_or("matrix") {
        "victim" => return victim(),
        "cancel" => return cancel(),
        _ => {}
    }
    let input = match raven_capture_integrity::open("ci:input", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => return fail("input open failed"),
    };
    let output = match raven_capture_integrity::open("ci:output", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => return fail("output open failed"),
    };
    let short = match raven_capture_integrity::open("ci:short", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => return fail("short open failed"),
    };
    let zero = match raven_capture_integrity::open("ci:zero", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => return fail("zero open failed"),
    };
    let error = match raven_capture_integrity::open("ci:error", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => return fail("error open failed"),
    };
    let oversize = match raven_capture_integrity::open("ci:oversize", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => return fail("oversize open failed"),
    };
    let call_file = match raven_capture_integrity::open("ci:call", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => return fail("call open failed"),
    };
    let delay_read = match raven_capture_integrity::open("ci:delay-read", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => return fail("delay-read open failed"),
    };
    let delay_write = match raven_capture_integrity::open("ci:delay-write", O_RDWR) {
        Ok(handle) => handle,
        Err(_) => return fail("delay-write open failed"),
    };

    if !run_input(input) {
        return fail("input-bounds failed");
    }
    println!("ci: input-bounds ok");
    if !run_output(output) {
        return fail("output no-disclosure failed");
    }
    println!("ci: output no-disclosure ok");
    if !run_short(short) {
        return fail("short copyback failed");
    }
    println!("ci: short copyback ok");
    if !run_unchanged(zero, None) {
        return fail("zero copyback failed");
    }
    println!("ci: zero copyback ok");
    if !run_unchanged(error, Some(Errno::EIO)) {
        return fail("error copyback failed");
    }
    println!("ci: error copyback ok");
    if !run_unchanged(oversize, Some(Errno::EPROTO)) {
        return fail("oversize copyback failed");
    }
    println!("ci: oversize copyback ok");
    if !run_call(call_file) {
        return fail("call in-out failed");
    }
    println!("ci: call in-out ok");
    if !run_barrier_read() {
        return fail("unmap read failed");
    }
    println!("ci: unmap-read ok");
    if !run_unmap_write(delay_write) {
        return fail("unmap write failed");
    }
    println!("ci: unmap-write ok");
    if !run_protect_read(delay_read) {
        return fail("protect read failed");
    }
    println!("ci: protect-read ok");
    if !run_exec() {
        return fail("exec failed");
    }
    println!("ci: exec ok");
    0
}
