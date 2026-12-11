// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Client that issues the held OPEN and is killed while vfsd is paused.

#![no_std]
#![no_main]

use raven_rt::entry;
use raven_rt::println;
use raven_scheme::Client;

entry!(main);

fn main(_args: raven_rt::Args) -> i32 {
    let client = Client::new();
    match client.open("file:/tmp/cancel-target", 1) {
        Ok(handle) => {
            let _ = client.close(handle);
            println!("vfs-cancel-client: opened");
            0
        }
        Err(error) => {
            println!("vfs-cancel-client: {}", error.description());
            1
        }
    }
}
