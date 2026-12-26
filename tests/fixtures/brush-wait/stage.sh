#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
out=build/qtest/brush-wait
mkdir -p "$out"
case "${1:-build}" in
    build) cargo xtask image --arch aarch64 --profile 0.1.0-ufs --output "$out/esp.img" ;;
    reuse)
        # getty uses the bootstrap shell. Update it along with the nested
        # shell on UFS when testing a new binary on an existing fixture.
        mcopy -o -i "$out/esp.img@@1M" ::/raven/initfs.img "$out/base.img"
        cargo run -q -p raven-b70-overlay -- "$out/base.img" "$out/initfs.img" \
            "/usr/bin/brush=$PWD/build/aarch64/brush:0755"
        mcopy -o -i "$out/esp.img@@1M" "$out/initfs.img" ::/raven/initfs.img
        ;;
    probe) ;;
    *) exit 2 ;;
esac
sysroot=$PWD/build/aarch64/sysroot
python3 addons/drivers/rump/gen-numbers.py crates/raven-abi/src/syscall.rs > "$out/raven_host_numbers.h"
clang --target=aarch64-unknown-ravenbsd --sysroot="$sysroot" -O2 -Wall -Wextra -Werror \
    -ffreestanding -fno-stack-protector -fno-pie -ffunction-sections -fdata-sections \
    -Iaddons/drivers/rump/include -I"$out" -c tests/fixtures/brush-wait/probe.c -o "$out/probe.o"
host=$(rustc -vV | sed -n 's/^host: //p')
lld=$(rustc --print sysroot)/usr/lib/rustlib/$host/bin/gcc-ld/ld.lld
"$lld" -static -Txtask/brush-aarch64.ld -z max-page-size=4096 --gc-sections \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/probe.o" \
    "$sysroot/usr/lib/libc.a" "$sysroot/usr/lib/crtn.o" -o "$out/probe"
if [ "${1:-}" = probe ]; then
    cargo run -q -p raven-initfs --features std --example mkinitfs -- \
        "$out/barrier.img" "/init=$PWD/$out/probe:0755"
    exit 0
fi
cp build/aarch64/0.1.0-ufs-root.img "$out/root.img"
cargo build -q -p ufs-inject
inject() {
    target/debug/ufs-inject --offset 17408 --size 268435456 \
        "$out/root.img" put "$1" "$2" --mode 0755
}
inject "$out/probe" /usr/bin/bw
inject build/aarch64/brush /usr/bin/brush
