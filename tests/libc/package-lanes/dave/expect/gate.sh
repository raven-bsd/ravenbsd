#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-156: build exactly one named package, expect, from the frozen package
# input and require the libc-world result row to be `built`. No --all, no
# subset and no second package name are accepted by this lane.
#
#   sh tests/libc/package-lanes/dave/expect/gate.sh
#
# The package's declared world `needs` (tcl) must already be staged under the
# out tree; this gate never rebuilds another package. Paths can be overridden
# with the K600_156_* variables used below.

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

ARCH=${K600_156_ARCH:-x86_64}
SYSROOT=${K600_156_SYSROOT:-$root/build/$ARCH/sysroot}
WORLD=${K600_156_WORLD:-$root/libc/ravenlibc/world.toml}
PACKAGES=${K600_156_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
OUT=${K600_156_OUT:-/tmp/opencode/k600-156/out}
RESULTS=${K600_156_RESULTS:-/tmp/opencode/k600-156/results}
CARGO=${K600_156_CARGO:-cargo}
HARNESS_TIMEOUT=${K600_156_TIMEOUT_SECS:-900}

for path in "$SYSROOT" "$WORLD" "$PACKAGES/expect/package.toml"; do
    if [ ! -e "$path" ]; then
        echo "K600-156: missing required input $path" >&2
        exit 2
    fi
done
if [ ! -d "$OUT/$ARCH/tcl/dest" ]; then
    echo "K600-156: declared dependency tcl is not staged under $OUT/$ARCH" >&2
    exit 2
fi

mkdir -p "$OUT" "$RESULTS" || exit 2
cd "$root" || exit 2

timeout 900 "$CARGO" run -q -p libc-world -- build expect \
    --arch "$ARCH" --jobs 1 --host-alias linux \
    --timeout-secs "$HARNESS_TIMEOUT" --world "$WORLD" --sysroot "$SYSROOT" \
    --packages "$PACKAGES" --out "$OUT" --results "$RESULTS" --keep
rc=$?
case $rc in
    0) ;;
    2|77)
        echo "K600-156: libc-world infrastructure error (exit $rc)" >&2
        exit "$rc"
        ;;
    *)
        echo "K600-156: libc-world build invocation failed (exit $rc)" >&2
        exit 1
        ;;
esac

result=$RESULTS/$ARCH/expect.json
if [ ! -f "$result" ]; then
    echo "K600-156: missing result $result" >&2
    exit 1
fi
status=$(sed -n 's/.*"status": *"\([^"]*\)".*/\1/p' "$result" | head -n 1)
printf 'expect\t%s\n' "$status"
if [ "$status" = "built" ]; then
    exit 0
fi
exit 1
