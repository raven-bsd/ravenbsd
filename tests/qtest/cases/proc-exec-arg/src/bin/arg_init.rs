// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S168b fixture init: replace this image with `/arg-child` so the child's `_start` observes the
//! exec frame the kernel installs.

#![no_std]
#![no_main]

extern crate alloc;

use core::sync::atomic::{AtomicU32, Ordering};
use raven_abi::errno::Errno;
use raven_rt::entry;
use raven_rt::exec::exec_image;
use raven_rt::println;

entry!(main);

static SIBLING: AtomicU32 = AtomicU32::new(0);

fn sibling(_: usize) {
    SIBLING.store(1, Ordering::Release);
    while SIBLING.load(Ordering::Acquire) == 1 {
        let _ = raven_rt::sys::nanosleep(1_000_000);
    }
    SIBLING.store(3, Ordering::Release);
}

fn check_failed_exec(image: &[u8]) -> Result<(), &'static str> {
    let thread = raven_rt::thread::spawn(sibling, 0, 64 * 1024).map_err(|_| "spawn sibling")?;
    for _ in 0..1000 {
        if SIBLING.load(Ordering::Acquire) == 1 {
            break;
        }
        let _ = raven_rt::sys::nanosleep(1_000_000);
    }
    if SIBLING.load(Ordering::Acquire) != 1 {
        return Err("sibling did not start");
    }
    // The syscall argument budget accepts these strings exactly. Building
    // the initial stack exceeds ARG_MAX once it adds the path and platform.
    let argument = alloc::vec![b'a'; 64 * 1024 - 1];
    let close = raven_rt::sys::memobj_create(4096).map_err(|_| "create CLOEXEC control")?;
    if exec_image(image, b"/arg-child", &[&argument, &argument], &[], &[close]) != Err(Errno::E2BIG)
    {
        return Err("expected stack E2BIG");
    }
    raven_rt::sys::handle_close(close).map_err(|_| "failed exec closed a handle")?;
    SIBLING.store(2, Ordering::Release);
    for _ in 0..1000 {
        if thread.is_finished() {
            break;
        }
        let _ = raven_rt::sys::nanosleep(1_000_000);
    }
    if !thread.is_finished() || SIBLING.load(Ordering::Acquire) != 3 {
        return Err("failed exec retired sibling");
    }
    thread.join().map_err(|_| "join sibling")
}

fn main(_args: raven_rt::Args) -> i32 {
    println!("proc-exec-arg: init");
    let archive = match raven_rt::map_initfs() {
        Ok(archive) => archive,
        Err(error) => {
            println!("proc-exec-arg: init map error {error:?}");
            return 1;
        }
    };
    let initfs = match raven_initfs::Initfs::parse(archive) {
        Ok(initfs) => initfs,
        Err(_) => {
            println!("proc-exec-arg: init image error");
            return 1;
        }
    };
    let child = match initfs.get("/arg-child") {
        Some(child) => child,
        None => {
            println!("proc-exec-arg: init missing child");
            return 1;
        }
    };
    if let Err(error) = check_failed_exec(child.data) {
        println!("proc-exec-arg: FAIL {error}");
        return 1;
    }
    println!("proc-exec-arg: stack failure preserved sibling");
    match exec_image(child.data, b"/arg-child", &[b"/arg-child"], &[], &[]) {
        Ok(()) => {
            println!("proc-exec-arg: init exec returned");
            1
        }
        Err(error) => {
            println!("proc-exec-arg: init exec error {error:?}");
            1
        }
    }
}
