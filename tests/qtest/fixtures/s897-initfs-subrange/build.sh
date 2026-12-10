#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S897 verified initfs subrange fixture for the selected architecture and pack
# build/fixtures/s897-initfs-subrange/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        rustflags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C lto=no -C link-arg=-T$root/userland/linker/aarch64.ld"
        ;;
    *)
        printf 's897-initfs-subrange: unsupported architecture %s\n' "$arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/s897-initfs-subrange
target_dir=build/qtest/s897-initfs-subrange-target
mkdir -p "$out" "$root/$target_dir"
# A 512 KiB payload makes the full-archive consumer span several 64-page batches, so the
# measured leaf/batch line exercises the multi-batch loop instead of a single transaction.
head -c 524288 /dev/zero | tr '\0' 'S' > "$out/s897.bin"
RUSTFLAGS="$rustflags" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/qtest/fixtures/s897-initfs-subrange/Cargo.toml \
        --bin s897-initfs-init --target "$target" --release
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$root/$target_dir/$target/release/s897-initfs-init:0755" \
    "/s897.txt=$root/tests/qtest/fixtures/s897-initfs-subrange/data/s897.txt:0644" \
    "/s897.bin=$out/s897.bin:0644"
