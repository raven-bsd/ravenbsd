#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the VF11 sync fixture, the UFS disk and the initfs that boots them.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

out=build/qtest/fixtures/io-sync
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
        echo "io-sync fixture: unsupported architecture $arch" >&2
        exit 2
        ;;
esac
target_dir=${CARGO_TARGET_DIR:-$root/target}

RUSTFLAGS="$rustflags" \
    cargo build --manifest-path "$root/tests/qtest/fixtures/io-sync/Cargo.toml" \
    --target "$target" --release --target-dir "$target_dir"

RUSTFLAGS="$rustflags" \
    cargo build -p raven-initfsd -p raven-ramfsd -p raven-vfsd -p raven-blockd -p fsd-ufs \
    --target "$target" --release --target-dir "$target_dir"

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$target_dir/$target/release/raven-io-sync:0755" \
    "/usr/libexec/sync-fail=$target_dir/$target/release/raven-io-sync-fail:0755" \
    "/usr/libexec/sync-count=$target_dir/$target/release/raven-io-sync-count:0755" \
    "/usr/libexec/initfsd=$target_dir/$target/release/raven-initfsd:0755" \
    "/usr/libexec/ramfsd=$target_dir/$target/release/raven-ramfsd:0755" \
    "/usr/libexec/vfsd=$target_dir/$target/release/raven-vfsd:0755" \
    "/usr/libexec/blockd=$target_dir/$target/release/raven-blockd:0755" \
    "/usr/libexec/fsd-ufs=$target_dir/$target/release/fsd-ufs:0755" \
    "/etc/mounts=$root/tests/qtest/fixtures/io-sync/mounts:0644" \
    "/etc/blockd.img=$root/build/fixtures/k55-ufs/disk.img:0444"
