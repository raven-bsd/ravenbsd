#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-195 nushell lane: build exactly one named package, nushell, against the
# Raven sysroot and the frozen world row. No sibling package is selected.
#
#   sh tests/libc/package-lanes/jorge/nushell/build.sh
#
# Inputs:
#   K600_195_ARCH          target architecture (default x86_64)
#   K600_195_SYSROOT       sysroot directory (default build/<arch>/sysroot)
#   K600_195_PACKAGES      ravenbsd-packages directory (default: discovered upwards)
#   K600_195_WORLD         world manifest (default libc/ravenlibc/world.toml)
#   K600_195_OUT           package build tree (default /tmp/opencode/k600-195/out)
#   K600_195_RESULTS       libc-world results directory (default /tmp/opencode/k600-195/results)
#   K600_195_EVIDENCE      evidence directory for the logs (default $K600_195_OUT/evidence)
#   K600_195_LIBC_WORLD    prebuilt libc-world binary
#   K600_195_PACK_TIMEOUT  sysroot build cap in seconds (default 600)
#   K600_195_BUILD_TIMEOUT package build cap in seconds (default 900)
#   K600_195_SKIP_PACK     use the existing sysroot instead of rebuilding it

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

ARCH=${K600_195_ARCH:-x86_64}
SYSROOT=${K600_195_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K600_195_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K600-195: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
WORLD=${K600_195_WORLD:-$root/libc/ravenlibc/world.toml}
OUT=${K600_195_OUT:-/tmp/opencode/k600-195/out}
RESULTS=${K600_195_RESULTS:-/tmp/opencode/k600-195/results}
EVIDENCE=${K600_195_EVIDENCE:-$OUT/evidence}
HARNESS=${K600_195_LIBC_WORLD:-}
PACK_TIMEOUT=${K600_195_PACK_TIMEOUT:-600}
BUILD_TIMEOUT=${K600_195_BUILD_TIMEOUT:-900}

[ -f "$WORLD" ] || {
    echo "K600-195: missing world manifest $WORLD" >&2
    exit 2
}
[ -f "$PACKAGES_DIR/nushell/package.toml" ] || {
    echo "K600-195: missing nushell package input under $PACKAGES_DIR" >&2
    exit 2
}
if [ -n "$HARNESS" ] && [ ! -x "$HARNESS" ]; then
    echo "K600-195: K600_195_LIBC_WORLD=$HARNESS is not executable" >&2
    exit 2
fi

mkdir -p "$OUT" "$RESULTS" "$EVIDENCE"
cd "$root" || exit 2

if [ "${K600_195_SKIP_PACK:-0}" != "1" ]; then
    timeout "$PACK_TIMEOUT" cargo xtask libc-pack --arch "$ARCH" >"$EVIDENCE/libc-pack.log" 2>&1 || {
        rc=$?
        echo "K600-195: libc-pack failed (exit $rc)" >&2
        tail -n 8 "$EVIDENCE/libc-pack.log" >&2
        exit "$rc"
    }
    timeout "$PACK_TIMEOUT" cargo xtask libc-link --arch "$ARCH" >"$EVIDENCE/libc-link.log" 2>&1 || {
        rc=$?
        echo "K600-195: libc-link failed (exit $rc)" >&2
        tail -n 8 "$EVIDENCE/libc-link.log" >&2
        exit "$rc"
    }
fi

log=$EVIDENCE/build-nushell.log
if [ -n "$HARNESS" ]; then
    timeout "$BUILD_TIMEOUT" "$HARNESS" build nushell \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
else
    timeout "$BUILD_TIMEOUT" cargo run -q -p libc-world -- build nushell \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
fi
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-195: libc-world infrastructure error for nushell (exit $rc)" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$RESULTS/$ARCH/nushell.json
status=not-built
if [ -f "$result" ]; then
    status=$(sed -n 's/.*"status":"\([^"]*\)".*/\1/p' "$result" | head -n 1)
    cp "$result" "$EVIDENCE/nushell.json"
fi
if [ "$status" = "built" ]; then
    echo "K600-195: nushell built"
    exit 0
fi
echo "K600-195: nushell $status (harness exit $rc)" >&2
tail -n 20 "$log" >&2
exit 1
