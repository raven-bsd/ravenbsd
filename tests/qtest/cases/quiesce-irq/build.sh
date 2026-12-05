#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S796 quiesce/TLB-shootdown fixture and pack build/quiesce-irq/initfs.img.
# The fixture is aarch64 only; another arch exits 77 so the qtest records a skip.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-${1:-aarch64}}
if [ "$arch" != aarch64 ]; then
    printf 'skipped: quiesce-irq is aarch64 only\n'
    exit 77
fi

out=$root/build/quiesce-irq
target_dir=${CARGO_TARGET_DIR:-$root/target}
binary=$target_dir/aarch64-unknown-none-softfloat/release/quiesce-irq-init
mkdir -p "$out"

RUSTFLAGS="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld" \
    cargo build \
    --manifest-path "$root/tests/qtest/cases/quiesce-irq/Cargo.toml" \
    --target aarch64-unknown-none-softfloat \
    --target-dir "$target_dir" \
    --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$binary:0755"
