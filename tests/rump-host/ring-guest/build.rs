// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Track the native ring fixture built by the guest staging script.

fn main() {
    // build.sh compiles the C adapter outside Cargo. Relink the guest even
    // when the only change was to the C sources or a shared header.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("none") {
        println!(
            "cargo::rerun-if-changed=../../../build/fixtures/rump-ring-arm64/librump_ring_fixture.a"
        );
    }
}
