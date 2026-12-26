#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S963 posix_fallocate fixture and pack
# build/qtest/fixtures/posix-fallocate/initfs.img. `/init` is the fixture; the product
# `initfsd`, `ramfsd` and `vfsd` binaries serve the real `file:` namespace.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

out=build/qtest/fixtures/posix-fallocate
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
        echo "posix-fallocate fixture: unsupported architecture $arch" >&2
        exit 2
        ;;
esac
target_dir=${CARGO_TARGET_DIR:-$root/target}
binary="$target_dir/$target/release/raven-posix-fallocate"

RUSTFLAGS="$rustflags" \
    cargo build --manifest-path "$root/tests/qtest/fixtures/posix-fallocate/Cargo.toml" \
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
