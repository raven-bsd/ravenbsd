#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S993 O_SYNC/O_DSYNC fixture and pack
# build/qtest/fixtures/sync-write/initfs.img. `/init` is the fixture; the product
# `initfsd`, `ramfsd` and `vfsd` binaries serve the real `file:` namespace.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

out=build/qtest/fixtures/sync-write
mkdir -p "$out"
arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        rustflags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld"
        ;;
    *)
        echo "sync-write fixture: unsupported architecture $arch" >&2
        exit 2
        ;;
esac
target_dir=${CARGO_TARGET_DIR:-$root/target}
binary="$target_dir/$target/release/raven-sync-write"

RUSTFLAGS="$rustflags" \
    cargo build --manifest-path "$root/tests/qtest/fixtures/sync-write/Cargo.toml" \
    --target "$target" --release --target-dir "$target_dir"

RUSTFLAGS="$rustflags" \
    cargo build -p raven-initfsd -p raven-ramfsd -p raven-vfsd \
    --target "$target" --release --target-dir "$target_dir"

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$binary:0755" \
    "/usr/libexec/initfsd=$target_dir/$target/release/raven-initfsd:0755" \
    "/usr/libexec/ramfsd=$target_dir/$target/release/raven-ramfsd:0755" \
    "/usr/libexec/vfsd=$target_dir/$target/release/raven-vfsd:0755"
