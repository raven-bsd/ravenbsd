#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S788 capture-integrity fixture (`/init`, `/server`, `/client`, `/exec-target`)
# and pack build/fixtures/capture-integrity/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

out=build/fixtures/capture-integrity
target=build/qtest/capture-integrity-target
mkdir -p "$out" "$root/$target"
RUSTFLAGS="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/tests/qtest/fixtures/capture-integrity/linker.ld" \
    CARGO_TARGET_DIR="$root/$target" \
    cargo build --manifest-path tests/qtest/fixtures/capture-integrity/Cargo.toml \
        --target x86_64-unknown-none --release
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    /init="$root/$target/x86_64-unknown-none/release/raven-ci-init" \
    /server="$root/$target/x86_64-unknown-none/release/raven-ci-server" \
    /client="$root/$target/x86_64-unknown-none/release/raven-ci-client" \
    /exec-target="$root/$target/x86_64-unknown-none/release/raven-ci-exec"
