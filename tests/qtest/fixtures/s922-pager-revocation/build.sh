#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S922 pager write-revocation fixture (`/init`, `/server`) and pack
# build/fixtures/s922-pager-revocation/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

fixture=tests/qtest/fixtures/s922-pager-revocation
out=build/fixtures/s922-pager-revocation
mkdir -p "$out"
RUSTFLAGS="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/$fixture/linker.ld" \
    cargo build --manifest-path "$fixture/Cargo.toml" -p raven-s922-pager \
    --target x86_64-unknown-none --release --target-dir "$out/target"
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    /init="$out/target/x86_64-unknown-none/release/raven-s922-init" \
    /server="$out/target/x86_64-unknown-none/release/raven-s922-server"
