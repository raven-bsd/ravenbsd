// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

fn main() {
    // Compile the actual Pi serial mirror path against host-owned PL011 register storage.
    println!("cargo:rustc-check-cfg=cfg(raven_pi4)");
    println!("cargo:rustc-cfg=raven_pi4");
}
