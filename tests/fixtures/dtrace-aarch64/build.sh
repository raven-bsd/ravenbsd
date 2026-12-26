#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S801 aarch64 fixture: the qtest init image and the diagnostic probe the
# `dtrace-diag-aarch64` profile stages at `/usr/bin/dtrace-probe`.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

out=build/fixtures/dtrace-aarch64
mkdir -p "$out"
arch=${RAVEN_QT_ARCH:-aarch64}
case "$arch" in
    aarch64)
        target=aarch64-unknown-none-softfloat
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld"
        ;;
    *)
        echo "dtrace-aarch64 fixture: only aarch64 is supported" >&2
        exit 1
        ;;
esac
manifest=tests/fixtures/dtrace-aarch64/Cargo.toml
target_dir=${CARGO_TARGET_DIR:-target}

RUSTFLAGS="$rustflags" \
    cargo build --manifest-path "$manifest" --target-dir "$target_dir" \
    -p raven-dtrace-aarch64 --target "$target" --release \
    --bin raven-dtrace-aarch64 --bin raven-dtrace-aarch64-probe

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    /init="$target_dir/$target/release/raven-dtrace-aarch64"

cp "$target_dir/$target/release/raven-dtrace-aarch64-probe" "$out/probe"

# The fixture is a standalone package; its generated lockfile is not part of the tree.
rm -f tests/fixtures/dtrace-aarch64/Cargo.lock
