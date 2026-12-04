#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S788 capture-integrity fixture (`/init`, `/server`, `/client`, `/exec-target`)
# for the arch the qtest selected (`RAVEN_QT_ARCH`) and pack
# build/fixtures/capture-integrity/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        rustflags="-C code-model=small -C relocation-model=static -C lto=no"
        linker="$root/tests/qtest/fixtures/capture-integrity/linker.ld"
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C lto=no"
        linker="$root/userland/linker/aarch64.ld"
        ;;
    *)
        echo "capture-integrity fixture: unsupported arch $arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/capture-integrity
target_dir=build/qtest/capture-integrity-target
mkdir -p "$out" "$root/$target_dir"
RUSTFLAGS="$rustflags -C link-arg=-T$linker" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/qtest/fixtures/capture-integrity/Cargo.toml \
        --target "$target" --release
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    /init="$root/$target_dir/$target/release/raven-ci-init" \
    /server="$root/$target_dir/$target/release/raven-ci-server" \
    /client="$root/$target_dir/$target/release/raven-ci-client" \
    /exec-target="$root/$target_dir/$target/release/raven-ci-exec"
