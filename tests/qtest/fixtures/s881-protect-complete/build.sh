#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S881 aarch64 protect-completion fixture and pack
# build/fixtures/s881-protect-complete/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-aarch64}
if [ "$arch" != aarch64 ]; then
    printf 'skipped: s881-protect-complete is aarch64 only\n'
    exit 77
fi

out=build/fixtures/s881-protect-complete
target_dir=build/qtest/s881-protect-complete-target
mkdir -p "$out" "$root/$target_dir"
RUSTFLAGS="-C relocation-model=static -C force-frame-pointers=yes -C lto=no -C link-arg=-T$root/userland/linker/aarch64.ld" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/qtest/fixtures/s881-protect-complete/Cargo.toml \
        --bin s881-protect-init --target aarch64-unknown-none-softfloat --release
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$root/$target_dir/aarch64-unknown-none-softfloat/release/s881-protect-init:0755"
