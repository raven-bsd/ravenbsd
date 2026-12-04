#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S32 capture-lifetime fixture (`/init`, `/server`, `/client`, `/canceller`) for the
# qtest-selected architecture and pack build/fixtures/s32-capture/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        linker=$root/tests/fixtures/s32-capture/linker.ld
        rustflags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$linker"
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        linker=$root/userland/linker/aarch64.ld
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$linker"
        ;;
    *)
        echo "s32-capture fixture: unsupported architecture $arch" >&2
        exit 1
        ;;
esac
target_dir=${CARGO_TARGET_DIR:-target}

out=build/fixtures/s32-capture
mkdir -p "$out"
RUSTFLAGS="$rustflags" \
    cargo build -p raven-s32-capture --target "$target" --release
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    /init="$target_dir/$target/release/raven-s32-init" \
    /server="$target_dir/$target/release/raven-s32-server" \
    /client="$target_dir/$target/release/raven-s32-client" \
    /canceller="$target_dir/$target/release/raven-s32-canceller"

# S800: the focused first-spawn image uses a controller that only starts `/server`.
if [ "${S32_SPAWN_EAGAIN:-0}" = "1" ]; then
    cargo run -q -p raven-initfs --features std --example mkinitfs -- \
        "$out/spawn-eagain.img" \
        /init="$target_dir/$target/release/raven-s32-spawn-eagain" \
        /server="$target_dir/$target/release/raven-s32-server"
fi
