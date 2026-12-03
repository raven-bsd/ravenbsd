#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-162 neovim lane: build exactly one named package, neovim, against the
# Raven sysroot and the shared world row. The frozen dependency inputs are
# staged before the acceptance invocation; this script never selects a second
# package in the neovim build.
#
#   sh tests/libc/package-lanes/phil/neovim/build.sh
#
# Inputs:
#   K600_162_ARCH          target architecture (default x86_64)
#   K600_162_SYSROOT       sysroot directory (default build/<arch>/sysroot)
#   K600_162_PACKAGES      ravenbsd-packages directory (default: discovered upwards)
#   K600_162_WORLD         world manifest (default libc/ravenlibc/world.toml)
#   K600_162_OUT           package build tree (default /tmp/opencode/k600-162/out)
#   K600_162_RESULTS       libc-world results directory (default /tmp/opencode/k600-162/results)
#   K600_162_DEPS_DIR      prebuilt dependency tree (default /media/bo/Rustworx/work/k600-build)
#   K600_162_DEP_RESULTS   dependency staging results (default <out>/../dep-results)
#   K600_162_PACK_TIMEOUT  sysroot build cap in seconds (default 600)
#   K600_162_BUILD_TIMEOUT package build cap in seconds (default 900)
#   K600_162_SKIP_PACK     use the existing sysroot instead of rebuilding it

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

ARCH=${K600_162_ARCH:-x86_64}
SYSROOT=${K600_162_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K600_162_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K600-162: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
WORLD=${K600_162_WORLD:-$root/libc/ravenlibc/world.toml}
OUT=${K600_162_OUT:-/tmp/opencode/k600-162/out}
RESULTS=${K600_162_RESULTS:-/tmp/opencode/k600-162/results}
DEPS_DIR=${K600_162_DEPS_DIR:-/media/bo/Rustworx/work/k600-build}
DEP_RESULTS=${K600_162_DEP_RESULTS:-$OUT/../dep-results}
PACK_TIMEOUT=${K600_162_PACK_TIMEOUT:-600}
BUILD_TIMEOUT=${K600_162_BUILD_TIMEOUT:-900}

[ -f "$WORLD" ] || {
    echo "K600-162: missing world manifest $WORLD" >&2
    exit 2
}
[ -f "$PACKAGES_DIR/neovim/package.toml" ] || {
    echo "K600-162: missing neovim package input under $PACKAGES_DIR" >&2
    exit 2
}

mkdir -p "$OUT" "$RESULTS"
cd "$root" || exit 2

if [ "${K600_162_SKIP_PACK:-0}" != "1" ]; then
    timeout "$PACK_TIMEOUT" cargo xtask libc-pack --arch "$ARCH" >"$OUT/libc-pack.log" 2>&1 || {
        rc=$?
        echo "K600-162: libc-pack failed (exit $rc)" >&2
        tail -n 8 "$OUT/libc-pack.log" >&2
        exit "$rc"
    }
    timeout "$PACK_TIMEOUT" cargo xtask libc-link --arch "$ARCH" >"$OUT/libc-link.log" 2>&1 || {
        rc=$?
        echo "K600-162: libc-link failed (exit $rc)" >&2
        tail -n 8 "$OUT/libc-link.log" >&2
        exit "$rc"
    }
fi

# Prebuilt dependency prefixes are inputs. Only the named neovim build runs in
# the acceptance invocation; this staging loop copies the already-built trees.
for need in libuv luajit; do
    if [ ! -d "$OUT/$ARCH/$need/dest" ]; then
        test -d "$DEPS_DIR/$ARCH/$need/dest" || {
            echo "K600-162: missing prebuilt dependency $DEPS_DIR/$ARCH/$need/dest" >&2
            exit 2
        }
        mkdir -p "$OUT/$ARCH/$need"
        cp -R "$DEPS_DIR/$ARCH/$need/dest" "$OUT/$ARCH/$need/dest"
    fi
done

# The six frozen neovim dependency inputs are absent from the shared wave
# tree. Stage each one with its own single-package invocation; the acceptance
# build below still selects only neovim.
mkdir -p "$DEP_RESULTS"
for need in lpeg msgpack tree-sitter unibilium libvterm luv; do
    if [ -d "$OUT/$ARCH/$need/dest" ]; then
        continue
    fi
    dep_log=$OUT/dep-$need-build.log
    timeout "$BUILD_TIMEOUT" cargo run -q -p libc-world -- build "$need" \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$DEP_RESULTS" --keep >"$dep_log" 2>&1
    rc=$?
    dep_status=not-built
    dep_result=$DEP_RESULTS/$ARCH/$need.json
    if [ -f "$dep_result" ]; then
        dep_status=$(sed -n 's/.*"status":"\([^"]*\)".*/\1/p' "$dep_result" | head -n 1)
    fi
    if [ "$rc" -ne 0 ] || [ "$dep_status" != "built" ]; then
        echo "K600-162: dependency $need $dep_status (harness exit $rc)" >&2
        tail -n 20 "$dep_log" >&2
        exit 1
    fi
done

log=$OUT/neovim-build.log
timeout "$BUILD_TIMEOUT" cargo run -q -p libc-world -- build neovim \
    --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
    --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
    --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-162: libc-world infrastructure error for neovim (exit $rc)" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$RESULTS/$ARCH/neovim.json
status=not-built
if [ -f "$result" ]; then
    status=$(sed -n 's/.*"status":"\([^"]*\)".*/\1/p' "$result" | head -n 1)
fi
if [ "$status" = "built" ]; then
    echo "K600-162: neovim built"
    exit 0
fi
echo "K600-162: neovim $status (harness exit $rc)" >&2
tail -n 20 "$log" >&2
exit 1
