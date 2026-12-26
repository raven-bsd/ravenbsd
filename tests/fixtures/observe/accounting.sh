#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
out=build/fixtures/accounting
sweep=0
if [ "${1:-}" = sweep ]; then
    out=build/fixtures/load-sweep
    sweep=1
fi
sysroot=${RAVENLIBC_SYSROOT:-$PWD/build/aarch64/sysroot}
if [ ! -f "$sysroot/usr/lib/libc.a" ]; then
    cargo xtask libc-pack --arch aarch64
fi
mkdir -p "$out"
python3 addons/drivers/rump/gen-numbers.py crates/raven-abi/src/syscall.rs > "$out/raven_host_numbers.h"
clang --target=aarch64-unknown-ravenbsd --sysroot="$sysroot" -O2 -Wall -Wextra -Werror \
    -ffreestanding -fno-stack-protector -fno-pie -ffunction-sections -fdata-sections \
    -DLOAD_SWEEP="$sweep" -Iaddons/drivers/rump/include -I"$out" \
    -c tests/fixtures/observe/accounting.c -o "$out/accounting.o"
host=$(rustc -vV | sed -n 's/^host: //p')
lld=$(rustc --print sysroot)/usr/lib/rustlib/$host/bin/gcc-ld/ld.lld
"$lld" -static -Txtask/brush-aarch64.ld -z max-page-size=4096 --gc-sections \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/accounting.o" \
    "$sysroot/usr/lib/libc.a" "$sysroot/usr/lib/crtn.o" -o "$out/accounting"
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" "/init=$PWD/$out/accounting:0755"
