#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
cd "$root"
out=build/fixtures/rump-platform
mkdir -p "$out"
package=build/rump-host
if [ ! -f "$package/include/raven_host_numbers.h" ]; then
    sh addons/drivers/rump/build.sh
fi
sysroot=$root/$package/sysroot
flags="--target=x86_64-unknown-none-elf --sysroot=$sysroot -ffreestanding -fno-stack-protector -fno-pie -I$package/include"
clang $flags -c tests/rump-host/platform-guest.c -o "$out/guest.o"
clang $flags -c "${RAVEN_MAC_SOURCE:-addons/drivers/rump/src/platform.c}" -o "$out/platform.o"
lld=$(rustc --print sysroot)/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld/ld.lld
"$lld" -static -Ttests/libc/target/x86_64.ld -z max-page-size=4096 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
    "$out/guest.o" "$out/platform.o" -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
    "$sysroot/usr/lib/crtn.o" -o "$out/init"
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" "/init=$root/$out/init:0755"
