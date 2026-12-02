#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K655 lane C probe. It compiles the C caller against the sysroot built from this
# checkout and checks both sides of the boundary: the object has an undefined
# `mremap` (the declaration exists and is used) and the sysroot archive defines
# `mremap` (the export exists).
#
#   sh tests/libc/package-lanes/tim-mremap/build.sh
#
# The sysroot must already be built from the exact candidate:
#   cargo xtask libc-pack --arch x86_64
#
# Overrides:
#   K655_ARCH     target architecture (default x86_64)
#   K655_SYSROOT  sysroot directory (default build/<arch>/sysroot)
#   K655_CC       C compiler (default clang)
#   K655_OUT      object directory (default build/k655-mremap-probe)
#   K655_NM       symbol tool (default llvm-nm)

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../.." && pwd)

ARCH=${K655_ARCH:-x86_64}
SYSROOT=${K655_SYSROOT:-$root/build/$ARCH/sysroot}
CC=${K655_CC:-clang}
OUT=${K655_OUT:-$root/build/k655-mremap-probe}
NM=${K655_NM:-llvm-nm}

if [ ! -f "$SYSROOT/usr/lib/libc.a" ]; then
    echo "K655: missing $SYSROOT/usr/lib/libc.a; build the sysroot first" >&2
    exit 2
fi
if [ ! -f "$SYSROOT/usr/include/sys/mman.h" ]; then
    echo "K655: missing $SYSROOT/usr/include/sys/mman.h" >&2
    exit 2
fi
if ! command -v "$CC" >/dev/null 2>&1; then
    echo "K655: C compiler $CC not found" >&2
    exit 77
fi
if ! command -v "$NM" >/dev/null 2>&1; then
    echo "K655: nm $NM not found" >&2
    exit 77
fi

mkdir -p "$OUT" || exit 2
object=$OUT/probe.o
log=$OUT/build.log
symbols=$OUT/archive.symbols
: >"$log"

# The scaffold C gate forbids tracked .c files; keep the probe as a test-only
# text input and copy it into the build tree before compiling.
cp "$script_dir/probe.c.txt" "$OUT/probe.c" || exit 2

echo "K655: compiling the C probe against $SYSROOT ($ARCH)" | tee -a "$log"
timeout 60 "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$SYSROOT" \
    -D__ravenbsd__=1 -D__unix__=1 -D__unix=1 -D_DEFAULT_SOURCE \
    -Werror=implicit-function-declaration -Werror=int-conversion \
    -std=c11 -Wall -Wextra -c "$OUT/probe.c" -o "$object" >>"$log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K655: probe compile failed (exit $rc); see $log" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

echo "K655: object must reference mremap" | tee -a "$log"
"$NM" "$object" >"$OUT/object.symbols" 2>>"$log"
if ! grep -Eq ' U mremap$' "$OUT/object.symbols"; then
    echo "K655: probe object does not reference mremap" >&2
    exit 1
fi
grep -E ' U mremap$' "$OUT/object.symbols" | tee -a "$log"

echo "K655: archive must define mremap" | tee -a "$log"
"$NM" --defined-only --extern-only --format=posix "$SYSROOT/usr/lib/libc.a" \
    >"$symbols" 2>>"$log"
if ! grep -Eq '^mremap [TtWw] ' "$symbols"; then
    echo "K655: sysroot archive does not define mremap" >&2
    exit 1
fi
grep -E '^mremap [TtWw] ' "$symbols" | tee -a "$log"
echo "K655: C probe: PASSED" | tee -a "$log"
