#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-196 openrsync lane: build exactly one named package, openrsync, from
# the frozen package input and require the libc-world result row to be
# `built`. The owned patch under tools/libc-world/patches/openrsync closes the
# OpenBSD header assumptions; this lane never rebuilds another package and
# never passes --all, a subset or a second package name.
#
#   sh tests/libc/package-lanes/dave/openrsync/build.sh
#
#   K600_196_SYSROOT   sysroot directory (default build/x86_64/sysroot)
#   K600_196_WORLD     world manifest (default libc/ravenlibc/world.toml)
#   K600_196_PACKAGES  frozen package inputs
#   K600_196_OUT       work tree (default /tmp/opencode/k600-196/out)
#   K600_196_RESULTS   result rows (default /tmp/opencode/k600-196/results)

set -u

if [ "$#" -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

arch=x86_64
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

SYSROOT=${K600_196_SYSROOT:-$root/build/$arch/sysroot}
WORLD=${K600_196_WORLD:-$root/libc/ravenlibc/world.toml}
PACKAGES=${K600_196_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
OUT=${K600_196_OUT:-/tmp/opencode/k600-196/out}
RESULTS=${K600_196_RESULTS:-/tmp/opencode/k600-196/results}
CARGO=${K600_196_CARGO:-cargo}

for path in "$SYSROOT" "$WORLD" "$PACKAGES/openrsync/package.toml"; do
    if [ ! -e "$path" ]; then
        echo "K600-196: missing required input $path" >&2
        exit 2
    fi
done

mkdir -p "$OUT" "$RESULTS" || exit 2
cd "$root" || exit 2

timeout 900 "$CARGO" run -q -p libc-world -- build openrsync \
    --arch "$arch" --jobs 1 --host-alias linux \
    --timeout-secs 900 --world "$WORLD" --sysroot "$SYSROOT" \
    --packages "$PACKAGES" --out "$OUT" --results "$RESULTS" --keep
rc=$?
case $rc in
    0) ;;
    2|77)
        echo "K600-196: libc-world infrastructure error (exit $rc)" >&2
        exit "$rc"
        ;;
    *)
        echo "K600-196: libc-world build invocation failed (exit $rc)" >&2
        exit 1
        ;;
esac

result=$RESULTS/$arch/openrsync.json
if [ ! -f "$result" ]; then
    echo "K600-196: missing result $result" >&2
    exit 1
fi
status=$(sed -n 's/.*"status": *"\([^"]*\)".*/\1/p' "$result" | head -n 1)
printf 'openrsync\t%s\n' "$status"
cat "$result"
if [ "$status" = "built" ]; then
    exit 0
fi
exit 1
