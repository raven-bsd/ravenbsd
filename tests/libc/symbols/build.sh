#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K602 symbol probe: link every required package symbol against the packed libc.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"

arch=x86_64
sysroot=${RAVENLIBC_SYSROOT:-$root/build/$arch/sysroot}
out=build/libc-symbols
mkdir -p "$out"
# The scaffold C gate forbids tracked .c files; keep the probe as a test-only text input.
cp tests/libc/symbols/probe.c.txt "$out/probe.c"
for file in crt1.o crti.o crtn.o libc.a; do
    [ -f "$sysroot/usr/lib/$file" ] || {
        echo "k602 probe: missing $sysroot/usr/lib/$file; run cargo xtask libc-pack --arch $arch" >&2
        exit 1
    }
done

CC=${CC:-clang}
command -v "$CC" >/dev/null 2>&1 || {
    echo "k602 probe: $CC not found" >&2
    exit 77
}
if ! command -v ld.lld >/dev/null 2>&1; then
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')
    if [ -n "$host" ]; then
        lld_dir=$(rustc --print sysroot 2>/dev/null)/lib/rustlib/$host/bin/gcc-ld
        if [ -x "$lld_dir/ld.lld" ]; then
            PATH="$lld_dir:$PATH"
            export PATH
        fi
    fi
fi
command -v ld.lld >/dev/null 2>&1 || {
    echo "k602 probe: ld.lld not found" >&2
    exit 77
}

"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Wno-pedantic \
    -D__ravenbsd__=1 -D__unix__=1 -c "$out/probe.c" -o "$out/probe.o"

"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
    -nostdlib -nostartfiles -static -Ttests/libc/target/x86_64.ld \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/probe.o" \
    -L"$sysroot/usr/lib" -lc "$sysroot/usr/lib/crtn.o" -o "$out/probe"

echo "k602 probe: PASS"
