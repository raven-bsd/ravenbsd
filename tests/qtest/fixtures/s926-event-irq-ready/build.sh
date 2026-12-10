#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S926 IRQ ready-list fixture and pack
# build/fixtures/s926-event-irq-ready/s926-event-irq-ready.img.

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
        echo "s926-event-irq-ready fixture: unsupported architecture $arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/s926-event-irq-ready
target_dir=build/qtest/s926-event-irq-ready-target
mkdir -p "$out" "$root/$target_dir"

RUSTFLAGS="$rustflags" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/qtest/fixtures/s926-event-irq-ready/Cargo.toml \
        --target "$target" --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/s926-event-irq-ready.img" \
    "/init=$root/$target_dir/$target/release/s926-event-irq-ready-init:0755"

rm -f tests/qtest/fixtures/s926-event-irq-ready/Cargo.lock
