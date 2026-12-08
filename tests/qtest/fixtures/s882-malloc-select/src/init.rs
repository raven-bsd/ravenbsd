// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S882 allocator-selection fixture: exercise the exported C allocator through the public ABI.
//!
//! R01 proves the selected backend is the hardened one by its documented bucket size (16 bytes
//! for a one-byte request; Tiny reports 8). The remaining checks exercise malloc/calloc/realloc/
//! alignment and concurrent allocation. R02 runs the invalid-free diagnosis in a disposable
//! child process.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // the C ABI calls are the subject of the test.

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use raven_abi::types::Handle;
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{RtSys, SpawnOptions, spawn};
use raven_rt::sys;

entry!(main);

unsafe extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn calloc(count: usize, size: usize) -> *mut c_void;
    fn realloc(pointer: *mut c_void, size: usize) -> *mut c_void;
    fn reallocarray(pointer: *mut c_void, count: usize, size: usize) -> *mut c_void;
    fn free(pointer: *mut c_void);
    fn malloc_usable_size(pointer: *mut c_void) -> usize;
    fn posix_memalign(out: *mut *mut c_void, align: usize, size: usize) -> i32;
    fn aligned_alloc(align: usize, size: usize) -> *mut c_void;
}

const WORKER_STACK: usize = 64 * 1024;
const WORKERS: usize = 4;
const WORKER_ROUNDS: usize = 256;

#[repr(align(16))]
struct Stack(#[allow(dead_code)] [u8; WORKER_STACK]);

static mut STACKS: [Stack; WORKERS] = [const { Stack([0; WORKER_STACK]) }; WORKERS];
static DONE: AtomicUsize = AtomicUsize::new(0);
static FAILED: AtomicBool = AtomicBool::new(false);

extern "C" fn worker(_arg: usize) -> ! {
    let mut round = 0usize;
    while round < WORKER_ROUNDS {
        let size = 1 + (round & 63);
        // SAFETY: the C allocator contract; the returned block is freed below.
        let pointer = unsafe { malloc(size) };
        if pointer.is_null() {
            FAILED.store(true, Ordering::Release);
            break;
        }
        // SAFETY: `pointer` has `size` writable bytes.
        unsafe {
            core::ptr::write_bytes(pointer.cast::<u8>(), 0x5a, size);
            free(pointer);
        }
        round = round.wrapping_add(1);
    }
    DONE.fetch_add(1, Ordering::Release);
    sys::thread_exit(0)
}

fn main(_args: raven_rt::Args) -> i32 {
    if let Err(message) = run() {
        println!("s882-malloc-select: fail {message}");
        return 1;
    }
    println!("s882-malloc-select: ok");
    0
}

fn run() -> Result<(), &'static str> {
    r01_hardened_backend()?;
    allocation_paths()?;
    concurrent_allocation()?;
    r02_invalid_free_child()?;
    Ok(())
}

/// R01: the exported `malloc` reaches the hardened bucket not the tiny backend.
fn r01_hardened_backend() -> Result<(), &'static str> {
    // SAFETY: the C allocator contract; the block is released below.
    let pointer = unsafe { malloc(1) };
    if pointer.is_null() {
        return Err("r01 malloc null");
    }
    // SAFETY: `pointer` is live.
    let usable = unsafe { malloc_usable_size(pointer) };
    // SAFETY: the block came from malloc and is released once.
    unsafe { free(pointer) };
    if usable != 16 {
        println!("s882-malloc-select: fail r01 usable={usable}");
        return Err("r01 wrong backend");
    }
    println!("s882-malloc-select: hardened usable=16");
    Ok(())
}

fn allocation_paths() -> Result<(), &'static str> {
    // SAFETY: the C allocator contract throughout; every block is released.
    unsafe {
        let block = malloc(32);
        if block.is_null() {
            return Err("alloc malloc null");
        }
        core::ptr::write_bytes(block.cast::<u8>(), 0x3c, 32);
        let grown = realloc(block, 128);
        if grown.is_null() {
            return Err("alloc realloc null");
        }
        if core::slice::from_raw_parts(grown.cast::<u8>(), 32).iter().any(|byte| *byte != 0x3c) {
            return Err("alloc realloc content");
        }
        free(grown);

        let array = calloc(8, 8);
        if array.is_null() {
            return Err("alloc calloc null");
        }
        if core::slice::from_raw_parts(array.cast::<u8>(), 64).iter().any(|byte| *byte != 0) {
            return Err("alloc calloc not zero");
        }
        free(array);

        let resized = reallocarray(core::ptr::null_mut(), 4, 16);
        if resized.is_null() {
            return Err("alloc reallocarray null");
        }
        free(resized);

        let mut aligned = core::ptr::null_mut();
        if posix_memalign(&mut aligned, 64, 96) != 0 || aligned.is_null() {
            return Err("alloc posix_memalign");
        }
        if aligned as usize & 63 != 0 {
            return Err("alloc posix_memalign alignment");
        }
        free(aligned);

        let exact = aligned_alloc(64, 128);
        if exact.is_null() {
            return Err("alloc aligned_alloc null");
        }
        if exact as usize & 63 != 0 {
            return Err("alloc aligned_alloc alignment");
        }
        free(exact);
        free(core::ptr::null_mut());
    }
    println!("s882-malloc-select: alloc ok");
    Ok(())
}

fn concurrent_allocation() -> Result<(), &'static str> {
    let base = core::ptr::addr_of_mut!(STACKS) as *mut Stack;
    let mut index = 0usize;
    while index < WORKERS {
        // SAFETY: the static array owns each worker stack; the pointer only names one slot.
        let stack = unsafe { base.add(index) };
        let top = stack as usize + WORKER_STACK;
        // SAFETY: the entry, stack and TLS argument follow THREAD_CREATE's contract.
        if sys::thread_create(Handle::SELF_PROC, worker as *const () as usize, top, index).is_err() {
            return Err("threads create");
        }
        index = index.wrapping_add(1);
    }
    while DONE.load(Ordering::Acquire) < WORKERS {
        let _ = sys::nanosleep(1_000_000);
    }
    if FAILED.load(Ordering::Acquire) {
        return Err("threads allocation");
    }
    println!("s882-malloc-select: threads ok");
    Ok(())
}

/// R02: an invalid free in a disposable child must be diagnosed and terminate the child.
fn r02_invalid_free_child() -> Result<(), &'static str> {
    let image = raven_rt::map_initfs().map_err(|_| "r02 initfs map")?;
    let initfs = Initfs::parse(image).map_err(|_| "r02 initfs parse")?;
    let child = spawn(
        &initfs,
        "/child",
        &SpawnOptions {
            args: &[],
            env: &[],
        },
    )
    .map_err(|_| "r02 spawn child")?;
    let mut code = 0i32;
    RtSys
        .proc_wait(child, &mut code)
        .map_err(|_| "r02 wait child")?;
    if code != 134 {
        println!("s882-malloc-select: fail r02 child exit={code}");
        return Err("r02 child not aborted");
    }
    println!("s882-malloc-select: r02 ok");
    Ok(())
}
