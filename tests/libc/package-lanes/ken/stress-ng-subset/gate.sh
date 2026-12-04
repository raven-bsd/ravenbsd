#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-202 stress-ng-subset lane gate: build exactly one named package,
# stress-ng-subset, from the frozen package input against the Raven sysroot
# from this checkout and require the libc-world result row to be `built`.
# No --all, subset or second package name is accepted by this lane.
#
#   sh tests/libc/package-lanes/ken/stress-ng-subset/gate.sh
#
# Inputs:
#   K600_202_ARCH          target architecture (default x86_64)
#   K600_202_SYSROOT       sysroot directory (default build/<arch>/sysroot)
#   K600_202_PACKAGES      ravenbsd-packages directory (default workspace path)
#   K600_202_WORLD         world manifest (default libc/ravenlibc/world.toml)
#   K600_202_OUT           package build tree (default /tmp/opencode/k600-202/out)
#   K600_202_RESULTS       libc-world results directory (default /tmp/opencode/k600-202/results)
#   K600_202_CARGO         cargo command (default cargo)
#   K600_202_TIMEOUT_SECS  package build cap in seconds (default 900)

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

ARCH=${K600_202_ARCH:-x86_64}
SYSROOT=${K600_202_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES=${K600_202_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
WORLD=${K600_202_WORLD:-$root/libc/ravenlibc/world.toml}
OUT=${K600_202_OUT:-/tmp/opencode/k600-202/out}
RESULTS=${K600_202_RESULTS:-/tmp/opencode/k600-202/results}
CARGO=${K600_202_CARGO:-cargo}
TIMEOUT_SECS=${K600_202_TIMEOUT_SECS:-900}

for path in "$SYSROOT" "$WORLD" "$PACKAGES/stress-ng-subset/package.toml"; do
    if [ ! -e "$path" ]; then
        echo "K600-202: missing required input $path" >&2
        exit 2
    fi
done

mkdir -p "$OUT" "$RESULTS" || exit 2
cd "$root" || exit 2

timeout "$TIMEOUT_SECS" "$CARGO" run -q -p libc-world -- build stress-ng-subset \
    --arch "$ARCH" --jobs 1 --host-alias linux \
    --timeout-secs "$TIMEOUT_SECS" --world "$WORLD" --sysroot "$SYSROOT" \
    --packages "$PACKAGES" --out "$OUT" --results "$RESULTS" --keep
rc=$?
case $rc in
    0) ;;
    2|77)
        echo "K600-202: libc-world infrastructure error (exit $rc)" >&2
        exit "$rc"
        ;;
    *)
        echo "K600-202: libc-world build invocation failed (exit $rc)" >&2
        exit 1
        ;;
esac

result=$RESULTS/$ARCH/stress-ng-subset.json
if [ ! -f "$result" ]; then
    echo "K600-202: missing package result $result" >&2
    exit 1
fi
status=$(sed -n 's/.*"status": *"\([^"]*\)".*/\1/p' "$result" | head -n 1)
printf 'stress-ng-subset\t%s\n' "$status"
if [ "$status" = "built" ]; then
    exit 0
fi
exit 1
