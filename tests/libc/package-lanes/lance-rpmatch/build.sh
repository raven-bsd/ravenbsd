#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K652 rpmatch probe. Two checks on the packed candidate `libc.a`:
#
#   1. the package-facing C ABI links: a C translation unit that calls
#      `int rpmatch(const char *)` is compiled and linked with the sysroot
#      crt objects and `-lc` (link-only, the result is Raven machine code);
#   2. the donor result contract runs: a `x86_64-unknown-none` host-run
#      program is linked against the same archive and executed natively,
#      checking the C-locale `YESEXPR`/`NOEXPR` answers.
#
#   sh tests/libc/package-lanes/lance-rpmatch/build.sh
#
#   K652_SYSROOT  sysroot directory (default build/x86_64/sysroot)
#   K652_OUT      probe output directory (default build/k652-rpmatch-probe)
#   K652_CC       C compiler (default clang)
#   K652_RUSTC    rustc binary (default rustc)
#   K652_LLD      ld.lld binary (default: discovered on PATH or in the rustup
#                 host toolchain)

set -eu

arch=x86_64
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../.." && pwd)

SYSROOT=${K652_SYSROOT:-$root/build/$arch/sysroot}
OUT=${K652_OUT:-$root/build/k652-rpmatch-probe}
CC=${K652_CC:-clang}
RUSTC=${K652_RUSTC:-rustc}
LLD=${K652_LLD:-}

for file in crt1.o crti.o crtn.o libc.a; do
    if [ ! -f "$SYSROOT/usr/lib/$file" ]; then
        echo "K652 probe: missing $SYSROOT/usr/lib/$file; run cargo xtask libc-pack --arch $arch" >&2
        exit 77
    fi
done

command -v "$CC" >/dev/null 2>&1 || {
    echo "K652 probe: $CC not found" >&2
    exit 77
}
command -v "$RUSTC" >/dev/null 2>&1 || {
    echo "K652 probe: $RUSTC not found" >&2
    exit 77
}

if [ -z "$LLD" ]; then
    LLD=$(command -v ld.lld || true)
    if [ -z "$LLD" ]; then
        host=$("$RUSTC" -vV 2>/dev/null | sed -n 's/^host: //p')
        if [ -n "$host" ]; then
            candidate=$("$RUSTC" --print sysroot 2>/dev/null)/lib/rustlib/$host/bin/gcc-ld/ld.lld
            if [ -x "$candidate" ]; then
                LLD=$candidate
            fi
        fi
    fi
fi
if [ -z "$LLD" ] || [ ! -x "$LLD" ]; then
    echo "K652 probe: ld.lld not found" >&2
    exit 77
fi

mkdir -p "$OUT"

# 1. The C ABI link probe.
cp "$script_dir/rpmatch_symbol_probe.c.txt" "$OUT/rpmatch_symbol_probe.c"
"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$SYSROOT" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Wno-pedantic \
    -D__ravenbsd__=1 -D__unix__=1 -D__unix=1 \
    -Werror=implicit-function-declaration -Werror=int-conversion \
    -c "$OUT/rpmatch_symbol_probe.c" -o "$OUT/rpmatch_symbol_probe.o"
"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$SYSROOT" -fuse-ld=lld \
    -nostdlib -nostartfiles -static -T"$root/tests/libc/target/x86_64.ld" \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    "$SYSROOT/usr/lib/crt1.o" "$SYSROOT/usr/lib/crti.o" "$OUT/rpmatch_symbol_probe.o" \
    -L"$SYSROOT/usr/lib" -lc "$SYSROOT/usr/lib/crtn.o" \
    -o "$OUT/rpmatch_symbol_probe"
echo "K652 C symbol probe: PASS"

# 2. The donor result contract, on the same archive.
"$RUSTC" --edition 2024 --crate-type lib --emit=obj \
    --target "$arch-unknown-none" \
    -C panic=abort -C opt-level=z -C relocation-model=pic \
    -o "$OUT/rpmatch_probe.o" "$script_dir/rpmatch_probe.rs"
"$LLD" -static --gc-sections -e _start \
    -o "$OUT/rpmatch_probe" "$OUT/rpmatch_probe.o" "$SYSROOT/usr/lib/libc.a"
"$OUT/rpmatch_probe"

echo "K652 rpmatch probe: PASS"
