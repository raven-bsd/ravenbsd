#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S921 DMA/entropy/diagnostics fixture and pack
# build/fixtures/s921-dma-entropy-diag/initfs.img.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

out=build/fixtures/s921-dma-entropy-diag
target_dir=build/qtest/s921-dma-entropy-diag-target
mkdir -p "$out"

RUSTFLAGS="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld" \
    CARGO_TARGET_DIR="$target_dir" \
    cargo build --manifest-path tests/qtest/fixtures/s921-dma-entropy-diag/guest/Cargo.toml \
    --target x86_64-unknown-none --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$target_dir/x86_64-unknown-none/release/raven-s921-dma-entropy-diag"
