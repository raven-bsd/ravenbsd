#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-189 libpng lane: build exactly one named package, libpng, from the
# frozen package input and require the libc-world result row to be `built`.
# No --all, subset or second package name is accepted by this lane.
#
#   sh tests/libc/package-lanes/stuart/libpng/gate.sh
#
# libpng's CMake hard-requires zlib (`find_package(ZLIB REQUIRED)`) and the
# world row declares that `needs` entry. The lane stages the already-built
# zlib prefix from the K600 build tree into the out tree; it never rebuilds
# zlib or any other package. The row builds the static library, which is what
# the static gate links.
#
# Inputs:
#   K600_189_ARCH          target architecture (default x86_64)
#   K600_189_SYSROOT       sysroot directory (default build/<arch>/sysroot)
#   K600_189_PACKAGES      ravenbsd-packages directory (default workspace path)
#   K600_189_WORLD         world manifest (default libc/ravenlibc/world.toml)
#   K600_189_OUT           package build tree (default /tmp/opencode/k600-189/out)
#   K600_189_RESULTS       libc-world results directory (default /tmp/opencode/k600-189/results)
#   K600_189_DEP_BUILD     tree holding the already-built zlib prefix
#                          (default /media/bo/Rustworx/work/k600-build)
#   K600_189_CARGO         cargo command (default cargo)
#   K600_189_TIMEOUT_SECS  package build cap in seconds (default 900)

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

ARCH=${K600_189_ARCH:-x86_64}
SYSROOT=${K600_189_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES=${K600_189_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
WORLD=${K600_189_WORLD:-$root/libc/ravenlibc/world.toml}
OUT=${K600_189_OUT:-/tmp/opencode/k600-189/out}
RESULTS=${K600_189_RESULTS:-/tmp/opencode/k600-189/results}
DEP_BUILD=${K600_189_DEP_BUILD:-/media/bo/Rustworx/work/k600-build}
CARGO=${K600_189_CARGO:-cargo}
TIMEOUT_SECS=${K600_189_TIMEOUT_SECS:-900}

for path in "$SYSROOT" "$WORLD" "$PACKAGES/libpng/package.toml"; do
    if [ ! -e "$path" ]; then
        echo "K600-189: missing required input $path" >&2
        exit 2
    fi
done

# Stage the declared zlib dependency prefix; it is an input, never a build.
if [ ! -d "$OUT/$ARCH/zlib/dest" ]; then
    source_dest=$DEP_BUILD/$ARCH/zlib/dest
    if [ ! -d "$source_dest" ]; then
        echo "K600-189: declared dependency zlib is not staged under $OUT/$ARCH and has no built prefix at $source_dest" >&2
        exit 2
    fi
    mkdir -p "$OUT/$ARCH/zlib" || exit 2
    cp -R "$source_dest" "$OUT/$ARCH/zlib/dest" || exit 2
fi

mkdir -p "$OUT" "$RESULTS" || exit 2
cd "$root" || exit 2

timeout "$TIMEOUT_SECS" "$CARGO" run -q -p libc-world -- build libpng \
    --arch "$ARCH" --jobs 1 --host-alias linux \
    --timeout-secs "$TIMEOUT_SECS" --world "$WORLD" --sysroot "$SYSROOT" \
    --packages "$PACKAGES" --out "$OUT" --results "$RESULTS" --keep
rc=$?
case $rc in
    0) ;;
    2|77)
        echo "K600-189: libc-world infrastructure error (exit $rc)" >&2
        exit "$rc"
        ;;
    *)
        echo "K600-189: libc-world build invocation failed (exit $rc)" >&2
        exit 1
        ;;
esac

result=$RESULTS/$ARCH/libpng.json
if [ ! -f "$result" ]; then
    echo "K600-189: missing package result $result" >&2
    exit 1
fi
status=$(sed -n 's/.*"status": *"\([^"]*\)".*/\1/p' "$result" | head -n 1)
printf 'libpng\t%s\n' "$status"
if [ "$status" = "built" ]; then
    exit 0
fi
exit 1
