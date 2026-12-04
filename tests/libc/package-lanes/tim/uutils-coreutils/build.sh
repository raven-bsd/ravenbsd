#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-204 uutils-coreutils lane: build exactly one named package, uutils-coreutils,
# against the Raven sysroot and the frozen world row. No sibling package is selected.
#
#   sh tests/libc/package-lanes/tim/uutils-coreutils/build.sh
#
# Inputs:
#   K600_204_ARCH          target architecture (default x86_64)
#   K600_204_SYSROOT       sysroot directory (default build/<arch>/sysroot)
#   K600_204_PACKAGES      ravenbsd-packages directory (default: discovered upwards)
#   K600_204_WORLD         world manifest (default libc/ravenlibc/world.toml)
#   K600_204_OUT           package build tree (default /tmp/opencode/k600-204/out)
#   K600_204_RESULTS       libc-world results directory (default /tmp/opencode/k600-204/results)
#   K600_204_EVIDENCE      evidence directory for the logs (default $K600_204_OUT/evidence)
#   K600_204_LIBC_WORLD    prebuilt libc-world binary
#   K600_204_PACK_TIMEOUT  sysroot build cap in seconds (default 600)
#   K600_204_BUILD_TIMEOUT package build cap in seconds (default 900)
#   K600_204_SKIP_PACK     use the existing sysroot instead of rebuilding it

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

ARCH=${K600_204_ARCH:-x86_64}
SYSROOT=${K600_204_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K600_204_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K600-204: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
WORLD=${K600_204_WORLD:-$root/libc/ravenlibc/world.toml}
OUT=${K600_204_OUT:-/tmp/opencode/k600-204/out}
RESULTS=${K600_204_RESULTS:-/tmp/opencode/k600-204/results}
EVIDENCE=${K600_204_EVIDENCE:-$OUT/evidence}
HARNESS=${K600_204_LIBC_WORLD:-}
PACK_TIMEOUT=${K600_204_PACK_TIMEOUT:-600}
BUILD_TIMEOUT=${K600_204_BUILD_TIMEOUT:-900}

[ -f "$WORLD" ] || {
    echo "K600-204: missing world manifest $WORLD" >&2
    exit 2
}
[ -f "$PACKAGES_DIR/uutils-coreutils/package.toml" ] || {
    echo "K600-204: missing uutils-coreutils package input under $PACKAGES_DIR" >&2
    exit 2
}
if [ -n "$HARNESS" ] && [ ! -x "$HARNESS" ]; then
    echo "K600-204: K600_204_LIBC_WORLD=$HARNESS is not executable" >&2
    exit 2
fi

mkdir -p "$OUT" "$RESULTS" "$EVIDENCE"
cd "$root" || exit 2

if [ "${K600_204_SKIP_PACK:-0}" != "1" ]; then
    timeout "$PACK_TIMEOUT" cargo xtask libc-pack --arch "$ARCH" >"$EVIDENCE/libc-pack.log" 2>&1 || {
        rc=$?
        echo "K600-204: libc-pack failed (exit $rc)" >&2
        tail -n 8 "$EVIDENCE/libc-pack.log" >&2
        exit "$rc"
    }
    timeout "$PACK_TIMEOUT" cargo xtask libc-link --arch "$ARCH" >"$EVIDENCE/libc-link.log" 2>&1 || {
        rc=$?
        echo "K600-204: libc-link failed (exit $rc)" >&2
        tail -n 8 "$EVIDENCE/libc-link.log" >&2
        exit "$rc"
    }
fi

log=$EVIDENCE/build-uutils-coreutils.log
if [ -n "$HARNESS" ]; then
    timeout "$BUILD_TIMEOUT" "$HARNESS" build uutils-coreutils \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
else
    timeout "$BUILD_TIMEOUT" cargo run -q -p libc-world -- build uutils-coreutils \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
fi
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-204: libc-world infrastructure error for uutils-coreutils (exit $rc)" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$RESULTS/$ARCH/uutils-coreutils.json
status=not-built
if [ -f "$result" ]; then
    status=$(sed -n 's/.*"status":"\([^"]*\)".*/\1/p' "$result" | head -n 1)
    cp "$result" "$EVIDENCE/uutils-coreutils.json"
fi
if [ "$status" = "built" ]; then
    echo "K600-204: uutils-coreutils built"
    exit 0
fi
echo "K600-204: uutils-coreutils $status (harness exit $rc)" >&2
tail -n 20 "$log" >&2
exit 1
