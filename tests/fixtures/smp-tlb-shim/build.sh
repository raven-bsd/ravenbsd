#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S210 two-CPU TLB late-ack fixture and pack build/fixtures/smp-tlb-shim/smp-tlb-shim.img.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-${1:-aarch64}}
if [ "$arch" != aarch64 ]; then
    printf 'skipped: smp-tlb-shim is aarch64 only\n'
    exit 77
fi

out=build/fixtures/smp-tlb-shim
mkdir -p "$out"
CARGO_TARGET_DIR="$out/target" \
RUSTFLAGS="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld" \
    cargo build --manifest-path tests/fixtures/smp-tlb-shim/Cargo.toml \
        --target aarch64-unknown-none-softfloat --release

target="$out/target/aarch64-unknown-none-softfloat/release/smp-tlb-shim-init"
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/smp-tlb-shim.img" "/init=$target:0755"
