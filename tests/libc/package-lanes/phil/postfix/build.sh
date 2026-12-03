#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-166: prove the postfix lane. The script links a C probe that names the
# resolver C symbols postfix needs (res_mkquery, res_send, res_search), then
# builds exactly one named package.
#
#   sh tests/libc/package-lanes/phil/postfix/build.sh
#
# Every invocation of the pinned libc-world harness builds one named package;
# never --all, a subset or several names.
#
# Inputs:
#   K600_166_ARCH          target architecture (default x86_64)
#   K600_166_SYSROOT       sysroot directory (default build/<arch>/sysroot)
#   K600_166_PACKAGES      ravenbsd-packages directory (default: discovered upwards)
#   K600_166_WORLD         world manifest (default libc/ravenlibc/world.toml)
#   K600_166_OUT           private package build tree
#   K600_166_RESULTS       libc-world results directory
#   K600_166_EVIDENCE      evidence directory for the logs and the probe
#   K600_166_LIBC_WORLD    prebuilt libc-world with --packages
#   K600_166_PACK_TIMEOUT  sysroot build cap in seconds (default 600)
#   K600_166_BUILD_TIMEOUT package build cap in seconds (default 900)
#   K600_166_SKIP_PACK     use the existing sysroot instead of rebuilding it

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

ARCH=${K600_166_ARCH:-x86_64}
SYSROOT=${K600_166_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K600_166_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K600-166: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
WORLD=${K600_166_WORLD:-$root/libc/ravenlibc/world.toml}
OUT=${K600_166_OUT:-/tmp/opencode/k600-166/lane-out}
RESULTS=${K600_166_RESULTS:-/tmp/opencode/k600-166/lane-results}
EVIDENCE=${K600_166_EVIDENCE:-$OUT/evidence}
HARNESS=${K600_166_LIBC_WORLD:-}
PACK_TIMEOUT=${K600_166_PACK_TIMEOUT:-600}
BUILD_TIMEOUT=${K600_166_BUILD_TIMEOUT:-900}

[ -f "$WORLD" ] || {
    echo "K600-166: missing world manifest $WORLD" >&2
    exit 2
}
[ -f "$PACKAGES_DIR/postfix/package.toml" ] || {
    echo "K600-166: missing postfix package input under $PACKAGES_DIR" >&2
    exit 2
}

mkdir -p "$OUT" "$RESULTS" "$EVIDENCE"
cd "$root" || exit 2

if [ "${K600_166_SKIP_PACK:-0}" != "1" ]; then
    timeout "$PACK_TIMEOUT" cargo xtask libc-pack --arch "$ARCH" >"$EVIDENCE/libc-pack.log" 2>&1 || {
        rc=$?
        echo "K600-166: libc-pack failed (exit $rc)" >&2
        tail -n 8 "$EVIDENCE/libc-pack.log" >&2
        exit "$rc"
    }
    timeout "$PACK_TIMEOUT" cargo xtask libc-link --arch "$ARCH" >"$EVIDENCE/libc-link.log" 2>&1 || {
        rc=$?
        echo "K600-166: libc-link failed (exit $rc)" >&2
        tail -n 8 "$EVIDENCE/libc-link.log" >&2
        exit "$rc"
    }
fi

# The C symbol probe: res_mkquery is called, res_send and res_search are
# referenced through their addresses, so the link fails when any export is absent.
cp "$script_dir/probe.c.txt" "$OUT/probe.c"
CC=${CC:-clang}
command -v "$CC" >/dev/null 2>&1 || {
    echo "K600-166: $CC not found" >&2
    exit 77
}
command -v ld.lld >/dev/null 2>&1 || {
    echo "K600-166: ld.lld not found" >&2
    exit 77
}
"$CC" --target="$ARCH-unknown-ravenbsd" --sysroot="$SYSROOT" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Wno-pedantic \
    -D__ravenbsd__=1 -D__unix__=1 -c "$OUT/probe.c" -o "$OUT/probe.o" \
    >"$EVIDENCE/probe-compile.log" 2>&1 || {
        rc=$?
        echo "K600-166: probe compile failed (exit $rc)" >&2
        tail -n 8 "$EVIDENCE/probe-compile.log" >&2
        exit "$rc"
    }
"$CC" --target="$ARCH-unknown-ravenbsd" --sysroot="$SYSROOT" -fuse-ld=lld \
    -nostdlib -nostartfiles -static -T"$root/tests/libc/target/$ARCH.ld" \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    "$SYSROOT/usr/lib/crt1.o" "$SYSROOT/usr/lib/crti.o" "$OUT/probe.o" \
    -L"$SYSROOT/usr/lib" -lc "$SYSROOT/usr/lib/crtn.o" -o "$OUT/probe" \
    >"$EVIDENCE/probe-link.log" 2>&1 || {
        rc=$?
        echo "K600-166: probe link failed (exit $rc)" >&2
        tail -n 8 "$EVIDENCE/probe-link.log" >&2
        exit "$rc"
    }
echo "K600-166: resolver probe PASS"

run_harness() {
    if [ -n "$HARNESS" ]; then
        timeout "$BUILD_TIMEOUT" "$HARNESS" "$@"
    else
        timeout "$BUILD_TIMEOUT" cargo run -q -p libc-world -- "$@"
    fi
}

if [ -n "$HARNESS" ] && [ ! -x "$HARNESS" ]; then
    echo "K600-166: K600_166_LIBC_WORLD=$HARNESS is not executable" >&2
    exit 2
fi

log=$EVIDENCE/build-postfix.log
run_harness build postfix \
    --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
    --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
    --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-166: libc-world infrastructure error for postfix (exit $rc)" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$RESULTS/$ARCH/postfix.json
status=not-built
if [ -f "$result" ]; then
    status=$(sed -n 's/.*"status":"\([^"]*\)".*/\1/p' "$result" | head -n 1)
    cp "$result" "$EVIDENCE/postfix.json"
fi
if [ "$status" = "built" ]; then
    echo "K600-166: postfix built"
    exit 0
fi
echo "K600-166: postfix $status (harness exit $rc)" >&2
exit 1
