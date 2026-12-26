#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the U3a permission-matrix fixture and pack build/fixtures/perm/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

out=build/fixtures/perm
mkdir -p "$out"

target=x86_64-unknown-none
target_dir=${CARGO_TARGET_DIR:-target}
rustflags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"

RUSTFLAGS="$rustflags" \
    cargo build -p raven-perm -p raven-initfsd -p raven-ramfsd -p raven-vfsd \
    --target "$target" --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$target_dir/$target/release/raven-perm" \
    "/usr/libexec/initfsd=$target_dir/$target/release/raven-initfsd" \
    "/usr/libexec/ramfsd=$target_dir/$target/release/raven-ramfsd" \
    "/usr/libexec/vfsd=$target_dir/$target/release/raven-vfsd"
