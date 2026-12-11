#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the VF08 isolation fixture and pack an initfs with real initfsd, ramfsd,
# vfsd and the controlled slow: provider.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

fixture=tests/qtest/fixtures/vfs-isolation-service
out=build/fixtures/vfs-isolation-service
mkdir -p "$out"

flags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"

RUSTFLAGS="$flags" cargo build --manifest-path "$fixture/Cargo.toml" \
    -p raven-vfs-isolation-service --target x86_64-unknown-none --release \
    --target-dir "$out/target"

RUSTFLAGS="$flags" cargo build -p raven-vfsd -p raven-initfsd -p raven-ramfsd \
    --target x86_64-unknown-none --release

target=${CARGO_TARGET_DIR:-$root/target}
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$out/target/x86_64-unknown-none/release/raven-vfs-iso-init" \
    "/server=$out/target/x86_64-unknown-none/release/raven-vfs-iso-slow" \
    "/sbin/vfsd=$target/x86_64-unknown-none/release/raven-vfsd" \
    "/sbin/initfsd=$target/x86_64-unknown-none/release/raven-initfsd" \
    "/sbin/ramfsd=$target/x86_64-unknown-none/release/raven-ramfsd" \
    "/etc/mounts=$fixture/mounts:0644"
