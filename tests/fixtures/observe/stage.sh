#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

# Test the shared release utilities directly from the AArch64 UFS profile.
set -eu

arch=aarch64
out=build/qtest/observe
mkdir -p "$out"
cargo xtask image --arch "$arch" --profile 0.1.0-ufs --output "$out/esp.img"
cp "build/$arch/0.1.0-ufs-root.img" "$out/root.img"

cargo build -q -p ufs-inject
inject() {
    target/debug/ufs-inject --offset 17408 --size 268435456 \
        "$out/root.img" put "$1" "$2" --mode 0755
}
sh tests/fixtures/observe/accounting.sh
inject build/fixtures/accounting/accounting /usr/bin/accounting
