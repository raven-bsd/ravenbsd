#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the vfsd qtest client and install it where the `vfsd-test` profile
# expects a generated file. The architecture is the one selected by the qtest
# harness (`RAVEN_QT_ARCH`), so the same case rows run on both targets.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        rustflags="-C code-model=small -C relocation-model=static -C lto=no"
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C lto=no"
        ;;
    *)
        echo "vfsd probe: unsupported qtest arch \`$arch\`" >&2
        exit 2
        ;;
esac

out=build/fixtures/vfsd-probe
mkdir -p "$out"

RUSTFLAGS="$rustflags -C link-arg=-T$root/userland/linker/$arch.ld" \
    cargo build -p raven-vfsd-probe --target "$target"

target_dir=${CARGO_TARGET_DIR:-$root/target}
cp "$target_dir/$target/debug/raven-vfsd-probe" "$out/probe"
cp "$target_dir/$target/debug/raven-vfsd-slowfs" "$out/slowfs"
cp "$target_dir/$target/debug/raven-vfsd-slow-client" "$out/slow-client"
