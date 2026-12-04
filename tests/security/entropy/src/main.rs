// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S790 GETRANDOM contract fixture.
//!
//! Detects the boot pool state with one `GRND_NONBLOCK` probe and then checks the full
//! blocking/nonblocking/error/zero-length matrix:
//!
//! * `entropy=none` (no qualified source): every read is `EAGAIN` and the buffer is untouched;
//!   invalid flags and impossible lengths are `EINVAL`; zero length is `Ok(0)`.
//! * a qualified board (`RDRAND` under `-cpu max`): blocking, nonblocking and `GRND_RANDOM`
//!   reads return full distinct buffers.
//!
//! A regression prints `entropy-fixture: fail ...` and exits nonzero.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys::syscall3;

entry!(main);

/// `getrandom` syscall number, mirroring `kernel/src/syscall/basic.rs`.
const GETRANDOM: usize = 0x08;
/// `AT_RANDOM` auxv key (the 16-byte startup random block).
const AT_RANDOM: usize = 25;
/// Do not wait for a qualified seed.
const GRND_NONBLOCK: u32 = 1;
/// The single qualified pool serves both request classes.
const GRND_RANDOM: u32 = 2;
/// An invalid flag bit (`GRND_INSECURE` is not part of this contract).
const INVALID_FLAG: u32 = 4;
/// Larger than `0x1FFF_FFFF`.
const OVERSIZE: usize = 0x2000_0000;

fn print_errno(label: &str, error: Errno) {
    println!("entropy-fixture: {label} errno={error:?}");
}

fn main(args: raven_rt::Args) -> i32 {
    let mut probe = [0u8; 16];
    let qualified = match getrandom(&mut probe, GRND_NONBLOCK) {
        Ok(16) => true,
        Err(Errno::EAGAIN) => false,
        Ok(other) => {
            println!("entropy-fixture: fail probe short={other}");
            return 1;
        }
        Err(error) => {
            print_errno("fail probe", error);
            return 1;
        }
    };

    // Donor order: flags are validated before the length and before the zero-length return.
    // SAFETY: the kernel rejects these calls before touching the (null) user pointer.
    let zero_with_bad_flags =
        unsafe { syscall3(GETRANDOM, 0, 0, INVALID_FLAG as usize) };
    if zero_with_bad_flags != Errno::EINVAL.to_ret() {
        println!("entropy-fixture: fail zero bad-flags ret={zero_with_bad_flags}");
        return 1;
    }

    // SAFETY: a zero length never reads or writes the user pointer.
    let zero = unsafe { syscall3(GETRANDOM, 0, 0, 0) };
    if zero != 0 {
        println!("entropy-fixture: fail zero ret={zero}");
        return 1;
    }
    println!("entropy-fixture: zero ok");

    let mut buffer = [0xa5u8; 32];
    if let Err(error) = getrandom(&mut buffer, INVALID_FLAG) {
        if error != Errno::EINVAL {
            print_errno("fail flags", error);
            return 1;
        }
    } else {
        println!("entropy-fixture: fail flags accepted");
        return 1;
    }
    if buffer != [0xa5u8; 32] {
        println!("entropy-fixture: fail flags wrote bytes");
        return 1;
    }
    println!("entropy-fixture: flags EINVAL");

    // SAFETY: an impossible length is rejected before any user copy.
    let oversize = unsafe { syscall3(GETRANDOM, buffer.as_mut_ptr() as usize, OVERSIZE, 0) };
    if oversize != Errno::EINVAL.to_ret() {
        println!("entropy-fixture: fail oversize ret={oversize}");
        return 1;
    }
    println!("entropy-fixture: oversize EINVAL");

    if qualified {
        qualified_rows(&args)
    } else {
        unqualified_rows(&args)
    }
}

/// The kernel-published `AT_RANDOM` pointer, when one is present.
fn at_random(args: &raven_rt::Args) -> Option<usize> {
    args.auxv(AT_RANDOM).filter(|pointer| *pointer != 0)
}

fn unqualified_rows(args: &raven_rt::Args) -> i32 {
    if at_random(args).is_some() {
        println!("entropy-fixture: fail weak at-random published");
        return 1;
    }
    println!("entropy-fixture: at-random absent");

    let mut buffer = [0xa5u8; 32];
    match getrandom(&mut buffer, GRND_NONBLOCK) {
        Err(Errno::EAGAIN) => {}
        Ok(count) => {
            println!("entropy-fixture: fail nonblock served count={count}");
            return 1;
        }
        Err(error) => {
            print_errno("fail nonblock", error);
            return 1;
        }
    }
    if buffer != [0xa5u8; 32] {
        println!("entropy-fixture: fail nonblock wrote bytes");
        return 1;
    }
    println!("entropy-fixture: nonblock EAGAIN unwritten=1");

    let mut buffer = [0xa5u8; 32];
    match getrandom(&mut buffer, 0) {
        Err(Errno::EAGAIN) => {}
        Ok(count) => {
            println!("entropy-fixture: fail blocking served count={count}");
            return 1;
        }
        Err(error) => {
            print_errno("fail blocking", error);
            return 1;
        }
    }
    if buffer != [0xa5u8; 32] {
        println!("entropy-fixture: fail blocking wrote bytes");
        return 1;
    }
    println!("entropy-fixture: blocking EAGAIN unwritten=1");

    match getrandom(&mut buffer, GRND_NONBLOCK | GRND_RANDOM) {
        Err(Errno::EAGAIN) => {}
        Ok(count) => {
            println!("entropy-fixture: fail random-flag served count={count}");
            return 1;
        }
        Err(error) => {
            print_errno("fail random-flag", error);
            return 1;
        }
    }
    println!("entropy-fixture: random-flag EAGAIN");
    println!("entropy-fixture: unqualified ok");
    0
}

fn qualified_rows(args: &raven_rt::Args) -> i32 {
    if at_random(args).is_none() {
        println!("entropy-fixture: fail qualified without at-random");
        return 1;
    }
    println!("entropy-fixture: at-random present");

    let mut blocking = [0u8; 32];
    match getrandom(&mut blocking, 0) {
        Ok(32) => {}
        Ok(count) => {
            println!("entropy-fixture: fail blocking short={count}");
            return 1;
        }
        Err(error) => {
            print_errno("fail blocking", error);
            return 1;
        }
    }
    if blocking.iter().all(|&byte| byte == 0) {
        println!("entropy-fixture: fail blocking zeros");
        return 1;
    }
    println!("entropy-fixture: blocking ok");

    let mut nonblock = [0u8; 32];
    if getrandom(&mut nonblock, GRND_NONBLOCK) != Ok(32) {
        println!("entropy-fixture: fail nonblock short");
        return 1;
    }
    if nonblock == blocking {
        println!("entropy-fixture: fail nonblock repeated");
        return 1;
    }
    println!("entropy-fixture: nonblock ok");

    let mut random = [0u8; 32];
    if getrandom(&mut random, GRND_RANDOM) != Ok(32) {
        println!("entropy-fixture: fail random-flag short");
        return 1;
    }
    if random == blocking || random == nonblock {
        println!("entropy-fixture: fail random-flag repeated");
        return 1;
    }
    println!("entropy-fixture: random-flag ok");
    println!("entropy-fixture: qualified ok");
    0
}

fn getrandom(buffer: &mut [u8], flags: u32) -> Result<usize, Errno> {
    // SAFETY: the kernel validates the user window and writes at most `buffer.len()` bytes into
    // the live slice.
    let result = unsafe {
        syscall3(
            GETRANDOM,
            buffer.as_mut_ptr() as usize,
            buffer.len(),
            flags as usize,
        )
    };
    Errno::from_ret(result)
}
