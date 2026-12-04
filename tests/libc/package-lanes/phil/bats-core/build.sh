#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-174 bats-core lane: build exactly one named package, bats-core, against
# the Raven sysroot and the shared world row. No sibling package is selected.
#
#   sh tests/libc/package-lanes/phil/bats-core/build.sh
#
# Inputs:
#   K600_174_ARCH          target architecture (default x86_64)
#   K600_174_SYSROOT       sysroot directory (default build/<arch>/sysroot)
#   K600_174_PACKAGES      ravenbsd-packages directory (default: discovered upwards)
#   K600_174_WORLD         world manifest (default libc/ravenlibc/world.toml)
#   K600_174_OUT           package build tree (default /tmp/opencode/k600-174/out)
#   K600_174_RESULTS       libc-world results directory (default /tmp/opencode/k600-174/results)
#   K600_174_PACK_TIMEOUT  sysroot build cap in seconds (default 600)
#   K600_174_BUILD_TIMEOUT package build cap in seconds (default 900)

set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

find_up() {
    directory=$1
    name=$2
    while :; do
        if [ -d "$directory/$name" ]; then
            printf '%s\n' "$directory/$name"
            return 0
        fi
        if [ "$directory" = "/" ]; then
            return 1
        fi
        directory=$(dirname -- "$directory")
    done
}

ARCH=${K600_174_ARCH:-x86_64}
SYSROOT=${K600_174_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K600_174_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K600-174: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
WORLD=${K600_174_WORLD:-$root/libc/ravenlibc/world.toml}
OUT=${K600_174_OUT:-/tmp/opencode/k600-174/out}
RESULTS=${K600_174_RESULTS:-/tmp/opencode/k600-174/results}
PACK_TIMEOUT=${K600_174_PACK_TIMEOUT:-600}
BUILD_TIMEOUT=${K600_174_BUILD_TIMEOUT:-900}

[ -f "$WORLD" ] || {
    echo "K600-174: missing world manifest $WORLD" >&2
    exit 2
}
[ -f "$PACKAGES_DIR/bats-core/package.toml" ] || {
    echo "K600-174: missing bats-core package input under $PACKAGES_DIR" >&2
    exit 2
}

mkdir -p "$OUT" "$RESULTS"
cd "$root" || exit 2

if [ ! -d "$SYSROOT" ]; then
    timeout "$PACK_TIMEOUT" cargo xtask libc-pack --arch "$ARCH" >"$OUT/libc-pack.log" 2>&1 || {
        rc=$?
        echo "K600-174: libc-pack failed (exit $rc)" >&2
        tail -n 8 "$OUT/libc-pack.log" >&2
        exit "$rc"
    }
    timeout "$PACK_TIMEOUT" cargo xtask libc-link --arch "$ARCH" >"$OUT/libc-link.log" 2>&1 || {
        rc=$?
        echo "K600-174: libc-link failed (exit $rc)" >&2
        tail -n 8 "$OUT/libc-link.log" >&2
        exit "$rc"
    }
fi

log=$OUT/bats-core-build.log
timeout "$BUILD_TIMEOUT" cargo run -q -p libc-world -- build bats-core \
    --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
    --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
    --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-174: libc-world infrastructure error for bats-core (exit $rc)" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$RESULTS/$ARCH/bats-core.json
status=not-built
if [ -f "$result" ]; then
    status=$(sed -n 's/.*"status":"\([^"]*\)".*/\1/p' "$result" | head -n 1)
fi
if [ "$status" = "built" ]; then
    echo "K600-174: bats-core built"
    exit 0
fi
echo "K600-174: bats-core $status (harness exit $rc)" >&2
tail -n 20 "$log" >&2
exit 1
