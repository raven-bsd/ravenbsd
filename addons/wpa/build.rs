// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use std::process::Command;

fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    println!("cargo:rerun-if-env-changed=RAVEN_NETBSD");
    for path in ["build.sh", "station.c", "ap.c", "runtime.c", "guest.c"] {
        println!("cargo:rerun-if-changed={path}");
    }
    assert!(
        Command::new("sh")
            .arg("build.sh")
            .status()
            .unwrap()
            .success()
    );
    println!("cargo:rustc-link-search=native={out}");
    println!("cargo:rustc-link-lib=static=raven_wpa");
}
