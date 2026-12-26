#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S798 aarch64 block-handle cell: the product init/blockd plus the counting disk
# fixture for the architecture selected by RAVEN_QT_ARCH, packed into one initfs.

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
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld"
        ;;
    *)
        echo "s798 block-handle fixture: unsupported qtest arch \`$arch\`" >&2
        exit 2
        ;;
esac

out=build/fixtures/s798-block-handle
mkdir -p "$out"

cargo xtask build user --arch "$arch" --release -p raven-init -p raven-blockd

fixture=$root/tests/qtest/cases/blockd-handle-aarch64-fixture
RUSTFLAGS="$rustflags" \
    cargo build --manifest-path "$fixture/Cargo.toml" \
    --target "$target" --release --target-dir "$out/fixture-target"

user=build/$arch/user
fixture_bin=$out/fixture-target/$target/release/s798-block-handle
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$user/raven-init:0755" \
    "/usr/libexec/blockd=$user/raven-blockd:0755" \
    "/usr/libexec/s798-block-handle=$fixture_bin:0755" \
    "/etc/services.d/s798disk.toml=$fixture/s798disk.toml:0644" \
    "/etc/services.d/blockd.toml=$fixture/blockd.toml:0644" \
    "/etc/services.d/s798client.toml=$fixture/client.toml:0644" \
    "/etc/svcd.conf=$fixture/svcd.conf:0644"

rm -f "$fixture/Cargo.lock"
