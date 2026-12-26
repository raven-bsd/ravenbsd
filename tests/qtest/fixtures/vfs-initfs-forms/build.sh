#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the read-only initfs PATH_FINAL fixture and pack
# build/fixtures/vfs-initfs-forms/initfs.img.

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
        printf 'vfs-initfs-forms: unsupported architecture %s\n' "$arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/vfs-initfs-forms
target_dir=${CARGO_TARGET_DIR:-target}
mkdir -p "$out" "$root/build/qtest/vfs-initfs-forms-target"
printf 'initfsd' > "$out/link"
printf 'read-only' > "$out/ro"

RUSTFLAGS="$rustflags" \
    cargo build -p raven-initfsd -p raven-vfsd --target "$target" --release

RUSTFLAGS="$rustflags" \
    CARGO_TARGET_DIR="$root/build/qtest/vfs-initfs-forms-target" \
    cargo build --manifest-path tests/qtest/fixtures/vfs-initfs-forms/Cargo.toml \
        --bin vfs-initfs-init --target "$target" --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$root/build/qtest/vfs-initfs-forms-target/$target/release/vfs-initfs-init:0755" \
    "/usr/libexec/initfsd=$root/$target_dir/$target/release/raven-initfsd:0755" \
    "/usr/libexec/vfsd=$root/$target_dir/$target/release/raven-vfsd:0755" \
    "/usr/libexec/ro=$out/ro:0444" \
    "/hex:2f7362696e2f6261642dff=$out/ro:0444" \
    "/usr/libexec/link=$out/link:0120777"
