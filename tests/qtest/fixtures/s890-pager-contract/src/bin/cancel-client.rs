// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Fault the controller-owned page. Only the survivor may complete this read.

#![no_std]
#![no_main]

use raven_abi::types::prot;
use raven_rt::{entry, println};
use raven_s890_pager::{O_READ, PAGE, fail, handle_close, map_object, open, unmap};

entry!(main);

fn main(args: raven_rt::Args) -> i32 {
    let survivor = args.get(1) == Some("survivor");
    let object = open("cancel:page", O_READ).unwrap_or_else(|_| fail("cancel client open"));
    let address =
        map_object(object, 0, PAGE, prot::READ, true).unwrap_or_else(|_| fail("cancel client map"));
    handle_close(object).unwrap_or_else(|_| fail("cancel client close"));
    println!(
        "pager-cancel: client ready {}",
        if survivor { "survivor" } else { "victim" }
    );
    // SAFETY: this is a live readable mapping; volatile forces the admitted PageIn.
    let value = unsafe { (address as *const u8).read_volatile() };
    if !survivor || value != 0x5a {
        fail("cancel client unexpected completion");
    }
    unmap(address, PAGE).unwrap_or_else(|_| fail("cancel client unmap"));
    println!("pager-cancel: survivor value=0x5a ok");
    0
}
