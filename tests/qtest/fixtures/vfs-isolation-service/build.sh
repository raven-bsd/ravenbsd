#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the VF08 isolation fixture and pack an initfs with real initfsd, ramfsd,
# vfsd and the controlled slow: provider.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

fixture=tests/qtest/fixtures/vfs-isolation-service
out=build/fixtures/vfs-isolation-service
mkdir -p "$out"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        flags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        flags="-C relocation-model=static -C force-frame-pointers=yes -C lto=no -C link-arg=-T$root/userland/linker/aarch64.ld"
        ;;
    *)
        echo "vfs-isolation-service fixture: unsupported architecture $arch" >&2
        exit 2
        ;;
esac

RUSTFLAGS="$flags" cargo build --manifest-path "$fixture/Cargo.toml" \
    -p raven-vfs-isolation-service --target "$target" --release \
    --target-dir "$out/target"

RUSTFLAGS="$flags" cargo build -p raven-vfsd -p raven-initfsd -p raven-ramfsd \
    --target "$target" --release

target_dir=${CARGO_TARGET_DIR:-$root/target}
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$out/target/$target/release/raven-vfs-iso-init" \
    "/server=$out/target/$target/release/raven-vfs-iso-slow" \
    "/usr/libexec/vfsd=$target_dir/$target/release/raven-vfsd" \
    "/usr/libexec/initfsd=$target_dir/$target/release/raven-initfsd" \
    "/usr/libexec/ramfsd=$target_dir/$target/release/raven-ramfsd" \
    "/etc/mounts=$fixture/mounts:0644"
