#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S928 capture pin/COW fixture (`/init`, `/server`) for the arch the qtest selected
# (`RAVEN_QT_ARCH`) and pack build/fixtures/s928-capture-pin-identity/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        rustflags="-C code-model=small -C relocation-model=static -C lto=no"
        linker="$root/tests/qtest/fixtures/s928-capture-pin-identity/linker.ld"
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C lto=no"
        linker="$root/userland/linker/aarch64.ld"
        ;;
    *)
        echo "s928-capture-pin-identity fixture: unsupported arch $arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/s928-capture-pin-identity
target_dir=build/qtest/s928-capture-pin-identity-target
mkdir -p "$out" "$root/$target_dir"
RUSTFLAGS="$rustflags -C link-arg=-T$linker" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/qtest/fixtures/s928-capture-pin-identity/Cargo.toml \
        --target "$target" --release
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    /init="$root/$target_dir/$target/release/raven-s928-init" \
    /server="$root/$target_dir/$target/release/raven-s928-server"

rm -f tests/qtest/fixtures/s928-capture-pin-identity/Cargo.lock
