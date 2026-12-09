#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S910 duplex data-plane/rights-collection fixture and pack
# build/fixtures/s910-duplex-gc/s910-duplex-gc.img.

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
        echo "s910-duplex-gc fixture: unsupported architecture $arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/s910-duplex-gc
target_dir=build/qtest/s910-duplex-gc-target
mkdir -p "$out" "$root/$target_dir"

RUSTFLAGS="$rustflags" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/qtest/fixtures/s910-duplex-gc/Cargo.toml \
        --target "$target" --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/s910-duplex-gc.img" \
    "/init=$root/$target_dir/$target/release/s910-duplex-gc-init:0755"

rm -f tests/qtest/fixtures/s910-duplex-gc/Cargo.lock
