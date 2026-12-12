// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S890 fault client: maps a pager object and drives the terminal-error cases.
//!
//! `pager:fault` touches a page whose PageIn always fails; the process must die from the page
//! fault instead of returning. `pager:dieout` stores and syncs a page whose pager dies during the
//! writeback; both the first sync and the retry must report `EIO`, never a false success.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::types::prot;
use raven_rt::entry;
use raven_rt::println;
use raven_s890_pager::{MS_SYNC, O_RDWR, PAGE, exit, fail, map_object, msync, open, write_word};

entry!(main);

fn main(args: raven_rt::Args) -> i32 {
    let path = match args.get(1) {
        Some(path) => path,
        None => fail("fault-client path"),
    };
    let object = match open(path, O_RDWR) {
        Ok(object) => object,
        Err(_) => fail("fault-client open"),
    };
    #[cfg(feature = "exit-order")]
    if path == "pager:dieout" {
        let gate = open("pager:gate", O_RDWR).unwrap_or_else(|_| fail("gate open"));
        let address = raven_s890_pager::exit_order_map(gate).unwrap_or_else(|_| fail("gate map"));
        // Prefault before the kernel exit barrier copies to this page with interrupts masked.
        unsafe { core::ptr::write_volatile(address as *mut u32, 0) };
        raven_rt::proc::set_command(raven_abi::types::Handle::SELF_PROC, "s890-exit-order")
            .unwrap_or_else(|_| fail("gate command"));
    }
    let address = match map_object(object, 0, PAGE, prot::READ | prot::WRITE, true) {
        Ok(address) => address,
        Err(_) => fail("fault-client map"),
    };
    println!("s890: fault-client fault {path}");
    // SAFETY: `address` is a one-page mapping of the pager object. The read is volatile so the
    // compiler cannot fold away the faulting instruction.
    let value = unsafe { core::ptr::read_volatile(address as *const u8) };
    if path == "pager:fault" {
        println!("s890: fault-client unexpected value={value}");
        exit(3);
    }
    // SAFETY: `address` is a one-page writable shared mapping of the pager object.
    unsafe {
        write_word(address, 0x4445_4144_4245_4546);
    }
    match msync(address, PAGE, MS_SYNC) {
        Err(Errno::EIO) => println!("s890: fault-client first eio"),
        Err(error) => {
            println!("s890: fault-client wrong error={}", error.0);
            exit(4);
        }
        Ok(()) => {
            println!("s890: fault-client unexpected first success");
            exit(5);
        }
    }
    // The failed writeback is terminal and retryable, not an orphaned `Writing` page: a retry
    // after the pager death must ask again and report `EIO`, not return a false success.
    match msync(address, PAGE, MS_SYNC) {
        Err(Errno::EIO) => println!("s890: transport error eio"),
        Err(error) => {
            println!("s890: fault-client retry error={}", error.0);
            exit(6);
        }
        Ok(()) => {
            println!("s890: fault-client false success");
            exit(7);
        }
    }
    0
}
