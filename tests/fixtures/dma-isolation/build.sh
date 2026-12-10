#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the DMA2 dma-isolation fixture and pack build/fixtures/dma-isolation/initfs-<arch>.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${1:?usage: build.sh <aarch64|x86_64>}
out=build/fixtures/dma-isolation
mkdir -p "$out"
target_dir=${CARGO_TARGET_DIR:-target}

case "$arch" in
    aarch64)
        target=aarch64-unknown-none-softfloat
        flags="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld"
        ;;
    x86_64)
        target=x86_64-unknown-none
        flags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"
        ;;
    *)
        echo "dma-isolation: unsupported arch $arch" >&2
        exit 2
        ;;
esac

RUSTFLAGS="$flags" cargo build -p raven-dma-isolation --target "$target" --release
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs-$arch.img" \
    /init="$target_dir/$target/release/raven-dma-isolation"
