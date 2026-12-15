#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"
fixture=tests/qtest/fixtures/s890-pager-contract
out=${PAGER_CANCEL_OUT:-build/fixtures/pager-cancel-retirement}
mkdir -p "$out"
RUSTFLAGS="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/$fixture/linker.ld" \
    cargo build --manifest-path "$fixture/Cargo.toml" \
    --bin raven-pager-cancel-init --bin raven-pager-cancel-client \
    --target x86_64-unknown-none --release --target-dir "$out/target"
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    /init="$out/target/x86_64-unknown-none/release/raven-pager-cancel-init" \
    /client="$out/target/x86_64-unknown-none/release/raven-pager-cancel-client"
