#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S957 x86 TLB-cost fixture and pack build/fixtures/tlb-cost-x86/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
if [ "$arch" != x86_64 ]; then
    printf 'skipped: tlb-cost-x86 is x86_64 only\n'
    exit 77
fi

out=build/fixtures/tlb-cost-x86
target_dir=build/qtest/tlb-cost-x86-target
mkdir -p "$out" "$root/$target_dir"
RUSTFLAGS="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/qtest/fixtures/tlb-cost-x86/Cargo.toml \
        --bin tlb-cost-x86-init --target x86_64-unknown-none --release
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$root/$target_dir/x86_64-unknown-none/release/tlb-cost-x86-init:0755"
