#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the B14a net-tools fixture and pack build/fixtures/b14-tools/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

out=build/fixtures/b14-tools
mkdir -p "$out"
target=x86_64-unknown-none
target_dir=${CARGO_TARGET_DIR:-target}

RUSTFLAGS="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld" \
    cargo build -p raven-b14-tools -p raven-ifconfig -p raven-nc -p netd --target "$target" --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    /init="$target_dir/$target/release/raven-b14-tools-init" \
    /usr/bin/ifconfig="$target_dir/$target/release/raven-ifconfig" \
    /usr/bin/nc="$target_dir/$target/release/raven-nc" \
    /usr/libexec/netd="$target_dir/$target/release/netd"
