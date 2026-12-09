// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S919 bootstrap stack and pathname staging fixture.
//!
//! Runs as `/init`. It proves the C8 block the kernel built from the used stack suffix by reading
//! its own `argc`, `argv[0]`, `AT_PAGESZ`, `AT_RANDOM` and `AT_EXECFN`, then drives the long and
//! non-UTF-8 pathname rows through the raw `OPEN` syscall so the kernel prints its staging and
//! allocation diagnostics.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Raw OPEN syscall; the block has a SAFETY comment.

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys::syscall4;

entry!(main);

/// `AT_PAGESZ`.
const AT_PAGESZ: usize = 6;
/// `AT_RANDOM`.
const AT_RANDOM: usize = 25;
/// `AT_EXECFN`.
const AT_EXECFN: usize = 31;
/// The C8 page size the kernel writes into `AT_PAGESZ`.
const PAGE: usize = 4096;

fn main(args: raven_rt::Args) -> i32 {
    if args.len() != 1
        || args.get(0) != Some("/init")
        || args.auxv(AT_PAGESZ) != Some(PAGE)
        || args.auxv(AT_RANDOM).unwrap_or(0) == 0
        || args.aux_string(AT_EXECFN) != Some("/init")
    {
        println!(
            "s919: bootstrap failed argc={} pagesz={:?} random={:?} execfn={:?}",
            args.len(),
            args.auxv(AT_PAGESZ),
            args.auxv(AT_RANDOM),
            args.aux_string(AT_EXECFN)
        );
        return 1;
    }
    println!(
        "s919: bootstrap argc={} pagesz={} random=present execfn=ok",
        args.len(),
        PAGE
    );

    let long = [b'a'; 256];
    match open_raw(&long) {
        Err(Errno::EINVAL) => println!("s919: long-path errno=EINVAL"),
        Ok(_) => {
            println!("s919: long-path unexpected-ok");
            return 1;
        }
        Err(error) => {
            println!("s919: long-path errno={error:?}");
            return 1;
        }
    }

    let invalid = [0xffu8, 0xfe, 0xfd, 0xfc];
    match open_raw(&invalid) {
        Err(Errno::EINVAL) => println!("s919: invalid-path errno=EINVAL"),
        Ok(_) => {
            println!("s919: invalid-path unexpected-ok");
            return 1;
        }
        Err(error) => {
            println!("s919: invalid-path errno={error:?}");
            return 1;
        }
    }

    println!("s919: ok");
    0
}

/// Issue one raw `OPEN` for `path`; both fixture paths are rejected before a scheme lookup.
fn open_raw(path: &[u8]) -> Result<usize, Errno> {
    // SAFETY: OPEN copies `path.len()` readable bytes from `path` and takes scalar flags and
    // mode. The buffer is a live fixture array.
    let ret = unsafe {
        syscall4(
            Syscall::OPEN as usize,
            path.as_ptr() as usize,
            path.len(),
            0,
            0,
        )
    };
    Errno::from_ret(ret)
}
