#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-194 meson lane: build exactly one named package, meson, against the
# Raven sysroot and the shared world row. The row's declared dependencies
# (python3 and perl) are staged with their own single-package invocations first
# so the meson invocation itself never selects a second package. The py builder
# installs the pure-Python source into the staged target python3 site-packages.
#
#   sh tests/libc/package-lanes/steve/meson/build.sh
#
# Inputs:
#   K600_194_ARCH          target architecture (default x86_64)
#   K600_194_SYSROOT       sysroot directory (default build/<arch>/sysroot)
#   K600_194_PACKAGES      ravenbsd-packages directory (default: discovered upwards)
#   K600_194_WORLD         world manifest (default libc/ravenlibc/world.toml)
#   K600_194_OUT           package build tree (default /tmp/opencode/k600-194/out)
#   K600_194_RESULTS       libc-world results directory (default /tmp/opencode/k600-194/results)
#   K600_194_EVIDENCE      evidence directory for the logs (default $K600_194_OUT/evidence)
#   K600_194_LIBC_WORLD    prebuilt libc-world binary
#   K600_194_PACK_TIMEOUT  sysroot build cap in seconds (default 600)
#   K600_194_BUILD_TIMEOUT package build cap in seconds (default 900)
#   K600_194_SKIP_PACK     use the existing sysroot instead of rebuilding it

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

ARCH=${K600_194_ARCH:-x86_64}
SYSROOT=${K600_194_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K600_194_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K600-194: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
WORLD=${K600_194_WORLD:-$root/libc/ravenlibc/world.toml}
OUT=${K600_194_OUT:-/tmp/opencode/k600-194/out}
RESULTS=${K600_194_RESULTS:-/tmp/opencode/k600-194/results}
EVIDENCE=${K600_194_EVIDENCE:-$OUT/evidence}
HARNESS=${K600_194_LIBC_WORLD:-}
PACK_TIMEOUT=${K600_194_PACK_TIMEOUT:-600}
BUILD_TIMEOUT=${K600_194_BUILD_TIMEOUT:-900}

[ -f "$WORLD" ] || {
    echo "K600-194: missing world manifest $WORLD" >&2
    exit 2
}
[ -f "$PACKAGES_DIR/meson/package.toml" ] || {
    echo "K600-194: missing meson package input under $PACKAGES_DIR" >&2
    exit 2
}

mkdir -p "$OUT" "$RESULTS" "$EVIDENCE"
cd "$root" || exit 2

if [ "${K600_194_SKIP_PACK:-0}" != "1" ]; then
    timeout "$PACK_TIMEOUT" cargo xtask libc-pack --arch "$ARCH" >"$EVIDENCE/libc-pack.log" 2>&1 || {
        rc=$?
        echo "K600-194: libc-pack failed (exit $rc)" >&2
        tail -n 8 "$EVIDENCE/libc-pack.log" >&2
        exit "$rc"
    }
    timeout "$PACK_TIMEOUT" cargo xtask libc-link --arch "$ARCH" >"$EVIDENCE/libc-link.log" 2>&1 || {
        rc=$?
        echo "K600-194: libc-link failed (exit $rc)" >&2
        tail -n 8 "$EVIDENCE/libc-link.log" >&2
        exit "$rc"
    }
fi

run_harness() {
    if [ -n "$HARNESS" ]; then
        timeout "$BUILD_TIMEOUT" "$HARNESS" "$@"
    else
        timeout "$BUILD_TIMEOUT" cargo run -q -p libc-world -- "$@"
    fi
}

# Stage a declared dependency with its own single-package invocation. A tree
# that already carries the dependency is reused, so a rerun rebuilds only
# meson itself.
stage_dependency() {
    name=$1
    if [ -d "$OUT/$ARCH/$name/dest" ]; then
        return 0
    fi
    log=$EVIDENCE/build-$name.log
    run_harness build "$name" \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
    rc=$?
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
        echo "K600-194: libc-world infrastructure error for $name (exit $rc)" >&2
        tail -n 10 "$log" >&2
        exit "$rc"
    fi
    status=not-built
    if [ -f "$RESULTS/$ARCH/$name.json" ]; then
        status=$(sed -n 's/.*"status":"\([^"]*\)".*/\1/p' "$RESULTS/$ARCH/$name.json" | head -n 1)
    fi
    if [ "$status" != "built" ]; then
        echo "K600-194: dependency $name $status (harness exit $rc)" >&2
        tail -n 20 "$log" >&2
        exit 1
    fi
}

stage_dependency python3
stage_dependency perl

if [ -n "$HARNESS" ] && [ ! -x "$HARNESS" ]; then
    echo "K600-194: K600_194_LIBC_WORLD=$HARNESS is not executable" >&2
    exit 2
fi

log=$EVIDENCE/build-meson.log
run_harness build meson \
    --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
    --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
    --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-194: libc-world infrastructure error for meson (exit $rc)" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$RESULTS/$ARCH/meson.json
status=not-built
if [ -f "$result" ]; then
    status=$(sed -n 's/.*"status":"\([^"]*\)".*/\1/p' "$result" | head -n 1)
    cp "$result" "$EVIDENCE/meson.json"
fi
if [ "$status" = "built" ]; then
    echo "K600-194: meson built"
    exit 0
fi
echo "K600-194: meson $status (harness exit $rc)" >&2
tail -n 20 "$log" >&2
exit 1
