#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-152: build exactly one named package, busybox, from the frozen package
# input and require the libc-world result row to be `built`. No --all, no
# subset and no second package name are accepted by this lane.
#
#   sh tests/libc/package-lanes/mark/busybox/gate.sh
#
# busybox declares no world `needs`, so this gate never stages or rebuilds
# another package. Paths can be overridden with the K600_152_* variables below.

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

ARCH=${K600_152_ARCH:-x86_64}
SYSROOT=${K600_152_SYSROOT:-$root/build/$ARCH/sysroot}
WORLD=${K600_152_WORLD:-$root/libc/ravenlibc/world.toml}
PACKAGES=${K600_152_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
OUT=${K600_152_OUT:-/tmp/opencode/k600-152/gate/out}
RESULTS=${K600_152_RESULTS:-/tmp/opencode/k600-152/gate/results}
CARGO=${K600_152_CARGO:-cargo}
HARNESS_TIMEOUT=${K600_152_TIMEOUT_SECS:-900}

for path in "$SYSROOT" "$WORLD" "$PACKAGES/busybox/package.toml"; do
    if [ ! -e "$path" ]; then
        echo "K600-152: missing required input $path" >&2
        exit 2
    fi
done

mkdir -p "$OUT" "$RESULTS" || exit 2
cd "$root" || exit 2

timeout 900 "$CARGO" run -q -p libc-world -- build busybox \
    --arch "$ARCH" --jobs 1 --host-alias linux \
    --timeout-secs "$HARNESS_TIMEOUT" --world "$WORLD" --sysroot "$SYSROOT" \
    --packages "$PACKAGES" --out "$OUT" --results "$RESULTS" --keep
rc=$?
case $rc in
    0) ;;
    2|77)
        echo "K600-152: libc-world infrastructure error (exit $rc)" >&2
        exit "$rc"
        ;;
    *)
        echo "K600-152: libc-world build invocation failed (exit $rc)" >&2
        exit 1
        ;;
esac

result=$RESULTS/$ARCH/busybox.json
if [ ! -f "$result" ]; then
    echo "K600-152: missing result $result" >&2
    exit 1
fi
status=$(sed -n 's/.*"status": *"\([^"]*\)".*/\1/p' "$result" | head -n 1)
printf 'busybox\t%s\n' "$status"
if [ "$status" = "built" ]; then
    exit 0
fi
exit 1
