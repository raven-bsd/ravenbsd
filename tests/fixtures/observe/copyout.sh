#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
arch=${RAVEN_QT_ARCH:?}
out=build/qtest/copyout-$arch
mkdir -p "$out"
case "$arch" in
    aarch64) console=ttyAMA0 ;;
    x86_64) console=ttyS0 ;;
    *) exit 77 ;;
esac
cargo xtask image --arch "$arch" --profile 0.1.0-ufs \
    --cmdline "console=$console loglevel=info log_destination=console" --output "$out/esp.img"
cp "build/$arch/0.1.0-ufs-root.img" "$out/root.img"
sysroot=$PWD/build/$arch/sysroot
python3 addons/drivers/rump/gen-numbers.py crates/raven-abi/src/syscall.rs > "$out/raven_host_numbers.h"
clang --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -O2 -Wall -Wextra -Werror \
    -ffreestanding -fno-stack-protector -fno-pie -ffunction-sections -fdata-sections \
    -Iaddons/drivers/rump/include -I"$out" -c tests/fixtures/observe/copyout.c -o "$out/copyout.o"
host=$(rustc -vV | sed -n 's/^host: //p')
lld=$(rustc --print sysroot)/usr/lib/rustlib/$host/bin/gcc-ld/ld.lld
"$lld" -static "-Txtask/brush-$arch.ld" -z max-page-size=4096 --gc-sections \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/copyout.o" \
    "$sysroot/usr/lib/libc.a" "$sysroot/usr/lib/crtn.o" -o "$out/copyout"
readelf -WSl "$out/copyout"
readelf -Ws "$out/copyout" | grep -E ' (initialized|zeroed)$'
cargo build -q -p ufs-inject
target/debug/ufs-inject --offset 17408 --size 268435456 "$out/root.img" \
    put "$out/copyout" /usr/bin/copyout --mode 0755
sha256sum "$out/"*.img "$out/copyout"
