// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! One-shot client for the `maps/lifetime` held-PageIn rows.
//!
//! It opens a `slowfs` file, maps the vfsd pager object, and faults the first page. In `held`
//! mode the provider holds the PageIn; the parent can kill the process (no-joiner row) or a
//! second child joins the same shared object. In `fail` mode the provider returns EIO and the
//! fault terminates the child.

#![no_std]
#![no_main]

use raven_abi::types::{Handle, prot};
use raven_proto_fs::{FILE_MAP_LEN, FileMapRequest, PROT_READ};
use raven_rt::entry;
use raven_scheme::Client;

entry!(main);

const PAGE: usize = 4096;
const READ: u32 = 1;

fn main(args: raven_rt::Args) -> i32 {
    let mut arguments = args.iter().skip(1);
    let mode = arguments.next().unwrap_or("held");
    if mode == "root-anchor" {
        return root_anchor();
    }
    let shared = arguments.next() == Some("shared");
    let path = if mode == "fail" {
        "file:/tmp/slow/fail"
    } else {
        "file:/tmp/slow/held"
    };
    let client = Client::new();
    let file = match client.open(path, READ) {
        Ok(file) => file,
        Err(_) => return 1,
    };
    let request = FileMapRequest::new(0, PAGE as u64, shared, PROT_READ);
    let mut encoded = [0u8; FILE_MAP_LEN];
    if request.encode(&mut encoded).is_err() {
        return 2;
    }
    let mut response = [0u8; 16];
    let length = match client.call(file, &encoded, &mut response) {
        Ok(length) => length,
        Err(_) => return 2,
    };
    if length < 8 {
        return 3;
    }
    let object = Handle(u32::from_le_bytes([
        response[0],
        response[1],
        response[2],
        response[3],
    ]));
    let _ = client.close(file);
    let address = match raven_rt::sys::map_object(object, 0, PAGE, prot::READ, shared) {
        Ok(address) => address,
        Err(_) => return 4,
    };
    let _ = raven_rt::sys::handle_close(object);
    let mut word = [0u8; 8];
    raven_rt::sys::copy_from_mapping(address, &mut word);
    let ok = word == [0, 1, 2, 3, 4, 5, 6, 7];
    raven_rt::sys::exit(if ok { 0 } else { 5 })
}

fn root_anchor() -> i32 {
    let client = Client::new();
    let Ok(ready) = client.open("ramfs:/root-ready", 2) else {
        return 10;
    };
    let Ok(go) = client.open("ramfs:/root-go", READ) else {
        return 11;
    };
    if raven_rt::proc::chroot("/tmp/root-origin/root-before").is_err() {
        return 12;
    }
    if client.pwrite(ready, 0, b"1").is_err() {
        return 13;
    }
    for (expected, reply) in [(b'1', b'2'), (b'2', b'3')] {
        let mut seen = false;
        for _ in 0..4000 {
            let mut byte = [0u8; 1];
            if client.pread(go, 0, &mut byte) == Ok(1) && byte[0] == expected {
                seen = true;
                break;
            }
            raven_rt::yield_now();
        }
        if !seen {
            return 14;
        }
        if expected == b'1' {
            let Ok(file) = client.open("file:/inside", READ) else {
                return 15;
            };
            let mut bytes = [0u8; 9];
            let read = client.read(file, 0, &mut bytes);
            let _ = client.close(file);
            if read != Ok(9) || &bytes != b"root-held" {
                return 16;
            }
            let mut cwd = [0u8; 16];
            if client.get_cwd(&mut cwd) != Ok(1) || cwd[0] != b'/' {
                return 17;
            }
        }
        if client.pwrite(ready, 0, &[reply]).is_err() {
            return 18;
        }
    }
    let _ = client.close(ready);
    let _ = client.close(go);
    0
}
