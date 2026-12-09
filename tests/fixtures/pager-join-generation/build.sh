#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S955 pager joined-generation acceptance fixture for the arch selected by
# RAVEN_QT_ARCH. The bounded delayed-joiner controller/server/waiter are the proven S914
# fixture; this script only repacks them under the S955 case so the acceptance command is
# self-contained. It packs build/fixtures/pager-join-generation/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        rustflags="-C code-model=small -C relocation-model=static -C lto=no"
        linker="$root/tests/qtest/fixtures/s914-pager-generation/linker.ld"
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C lto=no"
        linker="$root/userland/linker/aarch64.ld"
        ;;
    *)
        echo "pager-join-generation fixture: unsupported qtest arch \`$arch\`" >&2
        exit 2
        ;;
esac

fixture=tests/qtest/fixtures/s914-pager-generation
out=build/fixtures/pager-join-generation
target_dir=build/qtest/pager-join-generation-target
mkdir -p "$out" "$root/$target_dir"
RUSTFLAGS="$rustflags -C link-arg=-T$linker" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path "$fixture/Cargo.toml" \
        --target "$target" --release
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    /init="$root/$target_dir/$target/release/raven-s914-init" \
    /server="$root/$target_dir/$target/release/raven-s914-server" \
    /waiter="$root/$target_dir/$target/release/raven-s914-waiter"
