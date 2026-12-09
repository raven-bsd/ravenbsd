#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S919 stack/pathname fixture and pack
# build/fixtures/s919-stack-path-staging/s919-stack-path-staging.img.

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
        echo "s919-stack-path-staging fixture: unsupported architecture $arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/s919-stack-path-staging
target_dir=build/qtest/s919-stack-path-staging-target
mkdir -p "$out" "$root/$target_dir"

RUSTFLAGS="$rustflags" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/qtest/fixtures/s919-stack-path-staging/Cargo.toml \
        --target "$target" --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/s919-stack-path-staging.img" \
    "/init=$root/$target_dir/$target/release/s919-stack-path-staging-init:0755"

rm -f tests/qtest/fixtures/s919-stack-path-staging/Cargo.lock
