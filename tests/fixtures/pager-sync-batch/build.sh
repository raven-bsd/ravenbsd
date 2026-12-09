#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S930 pager sync-batch acceptance fixture for the arch selected by
# RAVEN_QT_ARCH. It packs build/fixtures/pager-sync-batch/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        rustflags="-C code-model=small -C relocation-model=static -C lto=no"
        linker="$root/tests/fixtures/pager-sync-batch/linker.ld"
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C lto=no"
        linker="$root/userland/linker/aarch64.ld"
        ;;
    *)
        echo "pager-sync-batch fixture: unsupported qtest arch \`$arch\`" >&2
        exit 2
        ;;
esac

fixture=tests/fixtures/pager-sync-batch
out=build/fixtures/pager-sync-batch
target_dir=build/qtest/pager-sync-batch-target
mkdir -p "$out" "$root/$target_dir"
RUSTFLAGS="$rustflags -C link-arg=-T$linker" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path "$fixture/Cargo.toml" \
        --target "$target" --release
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    /init="$root/$target_dir/$target/release/raven-s930-init" \
    /server="$root/$target_dir/$target/release/raven-s930-server"
