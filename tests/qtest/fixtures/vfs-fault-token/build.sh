#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the VF-13 vm/fault-token guest (`/init`) and the proven S891 pager server
# (`/server`) for the arch selected by RAVEN_QT_ARCH, then pack
# build/fixtures/vfs-fault-token/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        rustflags="-C code-model=small -C relocation-model=static -C lto=no"
        linker="$root/tests/qtest/fixtures/s891-pager-arm/linker.ld"
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C lto=no"
        linker="$root/userland/linker/aarch64.ld"
        ;;
    *)
        echo "vfs-fault-token fixture: unsupported qtest arch \\`$arch\\`" >&2
        exit 2
        ;;
esac

fixture=tests/qtest/fixtures/s891-pager-arm
out=build/fixtures/vfs-fault-token
target_dir=build/qtest/vfs-fault-token-target
mkdir -p "$out" "$root/$target_dir"
RUSTFLAGS="$rustflags -C link-arg=-T$linker" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path "$fixture/Cargo.toml" \
        --target "$target" --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    /init="$root/$target_dir/$target/release/raven-s891-fault-token" \
    /server="$root/$target_dir/$target/release/raven-s891-server"
