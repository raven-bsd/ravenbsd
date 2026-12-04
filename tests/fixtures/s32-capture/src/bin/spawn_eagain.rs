// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S800 first-spawn regression init: start `/server` and exit.

#![no_std]
#![no_main]

use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_s32_capture::map_initfs_image;

entry!(main);

fn main(_args: raven_rt::Args) -> i32 {
    let image = match map_initfs_image() {
        Ok(image) => image,
        Err(error) => {
            println!("s32: initfs map failed: {error:?}");
            return 1;
        }
    };
    let initfs = match Initfs::parse(image) {
        Ok(initfs) => initfs,
        Err(_) => {
            println!("s32: initfs parse failed");
            return 1;
        }
    };
    let options = SpawnOptions {
        args: &[],
        env: &[],
    };
    match spawn(&initfs, "/server", &options) {
        Ok(_) => {
            println!("s32: spawn /server ok");
            0
        }
        Err(error) => {
            println!("s32: spawn /server failed: {error:?}");
            1
        }
    }
}
