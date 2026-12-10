#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S975 demand-zero stack fixture and pack
# build/fixtures/thread-stack-lazy/thread-stack-lazy.img.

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
        echo "thread-stack-lazy fixture: unsupported architecture $arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/thread-stack-lazy
target_dir=build/qtest/thread-stack-lazy-target
mkdir -p "$out" "$root/$target_dir"

RUSTFLAGS="$rustflags" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/qtest/cases/thread-stack-lazy/Cargo.toml \
        --target "$target" --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/thread-stack-lazy.img" \
    "/init=$root/$target_dir/$target/release/thread-stack-lazy-init:0755"

rm -f tests/qtest/cases/thread-stack-lazy/Cargo.lock
