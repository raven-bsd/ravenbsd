// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

fn main() {
    if std::env::var_os("CARGO_FEATURE_BWFM_BINDING").is_none() {
        return;
    }

    // The test runner builds the two architecture-specific archives.
    // Track them so changing C code also relinks the Rust guest.
    for variable in ["RAVEN_BWFM_BINDING_LIB", "RAVEN_BWFM_BINDING_LIBC"] {
        println!("cargo:rerun-if-env-changed={variable}");
        let archive = std::env::var(variable).expect("run tests/rump-host/bwfm-binding.sh");
        println!("cargo:rerun-if-changed={archive}");
        println!("cargo:rustc-link-arg-examples={archive}");
    }
}
