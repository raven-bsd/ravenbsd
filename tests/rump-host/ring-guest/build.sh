#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"
out=$root/build/fixtures/rump-ring-arm64
mkdir -p "$out"
for source in addons/drivers/rump/src/nic_ring.c tests/rump-host/ring-guest/bridge.c; do
    clang --target=aarch64-unknown-none-elf \
        -Ilibc/ravenlibc/include -Ilibc/ravenlibc/arch/aarch64/include \
        -Ilibc/ravenlibc/abi/generated/include \
        -ffreestanding -fno-stack-protector -Iaddons/drivers/rump/include \
        -c "$source" -o "$out/$(basename "$source").o"
done
llvm-ar rcs "$out/librump_ring_fixture.a" "$out/nic_ring.c.o" "$out/bridge.c.o"
RUSTFLAGS="-C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/aarch64.ld -Lnative=$out" \
    cargo build -p raven-rump-ring-guest --target aarch64-unknown-none-softfloat
target_dir=${CARGO_TARGET_DIR:-$root/target}
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" "/init=$target_dir/aarch64-unknown-none-softfloat/debug/rump-ring-guest:0755"
