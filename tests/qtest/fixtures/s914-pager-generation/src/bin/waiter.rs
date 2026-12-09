// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S914 waiter: joins the in-flight writeback at nice 19 and reports the terminal result of the
//! generation it joined. The controller keeps the boot CPU busy with nice-0 spinners until its
//! retry has completed, so a successful retry cannot be mistaken for this waiter's result.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::types::prot;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::priority::{self, PRIO_PROCESS};
use raven_s914_pager::{
    MS_SYNC, O_RDWR, PAGE, fail, map_object, msync, nanosleep, open, write_word,
};

entry!(main);

const RETRIES: usize = 2000;
/// Let the controller start the first writeback after the ready signal.
const START_DELAY_NS: u64 = 300_000_000;
const SIGNAL_READY: u64 = 1;
const SIGNAL_JOINING: u64 = 2;

fn main(_args: raven_rt::Args) -> i32 {
    let object = match open_retry("pager:gen") {
        Ok(handle) => handle,
        Err(_) => fail("gen open"),
    };
    let signal = match open_retry("pager:signal") {
        Ok(handle) => handle,
        Err(_) => fail("signal open"),
    };
    let address = match map_object(object, 0, PAGE, prot::READ | prot::WRITE, true) {
        Ok(address) => address,
        Err(_) => fail("gen map"),
    };
    let signal_address = match map_object(signal, 0, PAGE, prot::READ | prot::WRITE, true) {
        Ok(address) => address,
        Err(_) => fail("signal map"),
    };
    if priority::setpriority(PRIO_PROCESS, 0, 19).is_err() {
        fail("waiter priority");
    }
    // SAFETY: `signal_address` is this process's writable shared signal page.
    unsafe {
        write_word(signal_address, SIGNAL_READY);
    }
    println!("s914: waiter ready");
    let _ = nanosleep(START_DELAY_NS);
    // SAFETY: the same writable shared signal page.
    unsafe {
        write_word(signal_address, SIGNAL_JOINING);
    }
    match msync(address, PAGE, MS_SYNC) {
        Err(Errno::EIO) => {
            println!("s914: waiter eio");
            0
        }
        Ok(()) => {
            println!("s914: waiter success");
            1
        }
        Err(_) => fail("waiter sync"),
    }
}

fn open_retry(path: &str) -> Result<raven_abi::types::Handle, Errno> {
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
