#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the K600-122 C ABI probe against the current sysroot as a static ET_EXEC.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
[ "$arch" = x86_64 ] || { echo "math-abi-probe: x86_64 only" >&2; exit 77; }

sysroot=${RAVENLIBC_SYSROOT:-$root/build/x86_64/sysroot}
out=$root/tests/libc/package-lanes/steve/math-abi-probe/work
mkdir -p "$out"

[ -f "$sysroot/usr/lib/libc.a" ] || cargo xtask libc-pack --arch x86_64
[ -f "$sysroot/usr/lib/crt1.o" ] || cargo xtask libc-link --arch x86_64

CC=${CC:-clang}
command -v ld.lld >/dev/null 2>&1 || {
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p' || true)
    lld_dir=$(rustc --print sysroot 2>/dev/null)/lib/rustlib/$host/bin/gcc-ld
    [ -x "$lld_dir/ld.lld" ] || { echo "math-abi-probe: ld.lld not found" >&2; exit 2; }
    PATH="$lld_dir:$PATH"
    export PATH
}

builtins=$sysroot/usr/lib/libclang_rt.builtins.a
if [ ! -f "$builtins" ]; then
    resource=$($CC --print-resource-dir)
    cp "$resource/lib/linux/libclang_rt.builtins-x86_64.a" "$builtins"
fi

"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -fno-builtin -D__ravenbsd__=1 -D__unix__=1 \
    -c tests/libc/package-lanes/steve/math-abi-probe/fixture.c -o "$out/fixture.o"

"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
    -nostdlib -nostartfiles -static -T tests/libc/target/x86_64.ld \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/fixture.o" \
    -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
    "$sysroot/usr/lib/crtn.o" -o "$out/mathabi"

echo "math-abi-probe: built $out/mathabi"
