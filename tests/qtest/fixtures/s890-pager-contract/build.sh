#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S890 pager-contract fixture (`/init`, `/server`, `/fault-client`) and pack
# build/fixtures/s890-pager-contract/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

fixture=tests/qtest/fixtures/s890-pager-contract
out=build/fixtures/s890-pager-contract
features=
if [ "${S890_EXIT_ORDER:-0}" = 1 ]; then
    out=build/fixtures/pager-exit-order
    features="--features exit-order"
fi
mkdir -p "$out"
RUSTFLAGS="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/$fixture/linker.ld" \
    cargo build --manifest-path "$fixture/Cargo.toml" -p raven-s890-pager $features \
    --target x86_64-unknown-none --release --target-dir "$out/target"
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    /init="$out/target/x86_64-unknown-none/release/raven-s890-init" \
    /server="$out/target/x86_64-unknown-none/release/raven-s890-server" \
    /fault-client="$out/target/x86_64-unknown-none/release/raven-s890-fault-client" \
    /probe="$out/target/x86_64-unknown-none/release/raven-s890-probe"
