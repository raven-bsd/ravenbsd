#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S792 sub-page MMIO probe and pack build/fixtures/mmio-offset/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

out=build/fixtures/mmio-offset
manifest=tests/qtest/cases/mmio-offset-probe/Cargo.toml
target_dir=$root/build/cargo/mmio-offset
mkdir -p "$out"
CARGO_TARGET_DIR="$target_dir" \
    RUSTFLAGS="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld" \
    cargo build --manifest-path "$manifest" --target aarch64-unknown-none-softfloat --release
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    /init="$target_dir/aarch64-unknown-none-softfloat/release/raven-mmio-offset-probe"
