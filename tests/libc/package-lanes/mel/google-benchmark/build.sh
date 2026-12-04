#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-183 google-benchmark lane: build exactly one named package,
# google-benchmark, from the frozen 1.10.0 package input and require the
# libc-world result row to be `built` with the benchmark static libraries and
# headers installed. The owned platform patch under
# tools/libc-world/patches/google-benchmark makes the cross-compile feature
# checks compile-only; the world row supplies the package options and PIC
# objects. This lane never rebuilds another package and never passes --all, a
# subset or a second package name.
#
#   sh tests/libc/package-lanes/mel/google-benchmark/build.sh
#
#   K600_183_SYSROOT   sysroot directory (default build/x86_64/sysroot)
#   K600_183_WORLD     world manifest (default libc/ravenlibc/world.toml)
#   K600_183_PACKAGES  frozen package inputs
#   K600_183_OUT       work tree (default /tmp/opencode/k600-183/out)
#   K600_183_RESULTS   result rows (default /tmp/opencode/k600-183/results)

set -u

if [ "$#" -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

arch=x86_64
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

SYSROOT=${K600_183_SYSROOT:-$root/build/$arch/sysroot}
WORLD=${K600_183_WORLD:-$root/libc/ravenlibc/world.toml}
PACKAGES=${K600_183_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
OUT=${K600_183_OUT:-/tmp/opencode/k600-183/out}
RESULTS=${K600_183_RESULTS:-/tmp/opencode/k600-183/results}
CARGO=${K600_183_CARGO:-cargo}

for path in "$SYSROOT" "$WORLD" "$PACKAGES/google-benchmark/package.toml" \
    "$PACKAGES/google-benchmark/benchmark-1.10.0.tar.gz"; do
    if [ ! -e "$path" ]; then
        echo "K600-183: missing required input $path" >&2
        exit 2
    fi
done

mkdir -p "$OUT" "$RESULTS" || exit 2
cd "$root" || exit 2

timeout 900 "$CARGO" run -q -p libc-world -- build google-benchmark \
    --arch "$arch" --jobs 1 --host-alias linux \
    --timeout-secs 900 --world "$WORLD" --sysroot "$SYSROOT" \
    --packages "$PACKAGES" --out "$OUT" --results "$RESULTS" --keep
rc=$?
case $rc in
    0) ;;
    2|77)
        echo "K600-183: libc-world infrastructure error (exit $rc)" >&2
        exit "$rc"
        ;;
    *)
        echo "K600-183: libc-world build invocation failed (exit $rc)" >&2
        exit 1
        ;;
esac

result=$RESULTS/$arch/google-benchmark.json
if [ ! -f "$result" ]; then
    echo "K600-183: missing result $result" >&2
    exit 1
fi
status=$(sed -n 's/.*"status": *"\([^"]*\)".*/\1/p' "$result" | head -n 1)
printf 'google-benchmark\t%s\n' "$status"
cat "$result"
if [ "$status" != "built" ]; then
    exit 1
fi

for artifact in usr/lib/libbenchmark.a usr/lib/libbenchmark_main.a \
    usr/include/benchmark/benchmark.h; do
    if [ ! -f "$OUT/$arch/google-benchmark/dest/$artifact" ]; then
        echo "K600-183: missing installed artifact $artifact" >&2
        exit 1
    fi
done
exit 0
