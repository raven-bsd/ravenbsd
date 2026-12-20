#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the net-b ring probe and install it where the profile expects a generated file.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

out=build/fixtures/b12b-net
mkdir -p "$out"

target_dir=${CARGO_TARGET_DIR:-$root/target}
if [ "${RAVEN_QT_ARCH:-x86_64}" = aarch64 ]; then
    RUSTFLAGS="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld" \
        cargo build -p raven-b12b-probe --target aarch64-unknown-none-softfloat --release
    cp "$target_dir/aarch64-unknown-none-softfloat/release/raven-b12b-probe" "$out/probe"
else
    RUSTFLAGS="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld" \
        cargo build -p raven-b12b-probe --target x86_64-unknown-none
    cp "$target_dir/x86_64-unknown-none/debug/raven-b12b-probe" "$out/probe"
fi
