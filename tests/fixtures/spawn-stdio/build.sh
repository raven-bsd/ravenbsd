#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the K600-138 spawn-stdio probes against the current sysroot:
#   spawn-stdio        the posix_spawn parent: pipe stdin, spawn /usr/bin/cat, 4 MiB stream
#   spawn-stdio-child  the spawned diagnostic: fdmap version and standard fd status

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
[ "$arch" = x86_64 ] || { echo "spawn-stdio: x86_64 only" >&2; exit 77; }

sysroot=${RAVENLIBC_SYSROOT:-$root/build/x86_64/sysroot}
out=$root/tests/fixtures/spawn-stdio/work
mkdir -p "$out"

# The sysroot must match the libc the image carries, not a stale earlier pack.
if [ ! -f "$sysroot/usr/lib/libc.a" ] || [ "$root/build/x86_64/libc.a" -nt "$sysroot/usr/lib/libc.a" ]; then
    cargo xtask libc-pack --arch x86_64
fi
[ -f "$sysroot/lib/libc.so.1" ] || { cargo xtask libc-link --arch x86_64; }
[ -f "$sysroot/usr/lib/crt1.o" ] || { cargo xtask libc-link --arch x86_64; }

CC=${CC:-clang}
command -v ld.lld >/dev/null 2>&1 || {
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p' || true)
    lld_dir=$(rustc --print sysroot 2>/dev/null)/usr/lib/rustlib/$host/bin/gcc-ld
    [ -x "$lld_dir/ld.lld" ] || { echo "spawn-stdio: ld.lld not found" >&2; exit 2; }
    PATH="$lld_dir:$PATH"
    export PATH
}

builtins=$sysroot/usr/lib/libclang_rt.builtins.a
if [ ! -f "$builtins" ]; then
    resource=$($CC --print-resource-dir)
    cp "$resource/lib/linux/libclang_rt.builtins-x86_64.a" "$builtins"
fi

for pair in probe:spawn-stdio reader:spawn-stdio-reader; do
    source=${pair%%:*}
    binary=${pair#*:}
    "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
        -std=gnu11 -O1 -g0 -D__ravenbsd__=1 -D__unix__=1 \
        -c "tests/fixtures/spawn-stdio/$source.c" -o "$out/$source.o"
    "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
        -nostdlib -nostartfiles -static -T tests/libc/target/x86_64.ld \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
        "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/$source.o" \
        -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
        "$sysroot/usr/lib/crtn.o" -o "$out/$binary"
done

for binary in spawn-stdio spawn-stdio-reader; do
    [ -x "$out/$binary" ] || { echo "spawn-stdio: $binary not built" >&2; exit 2; }
    readelf -h "$out/$binary" | grep -q 'Type:.*EXEC' || {
        echo "spawn-stdio: $binary is not ET_EXEC" >&2
        exit 2
    }
done
