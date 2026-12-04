#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-177 brush lane: build exactly one named package, brush, from the frozen
# in-tree package input and require the libc-world result row to be `built`.
# The invocation never passes --all, a subset or a second package name.
#
#   sh tests/libc/package-lanes/mark/brush/build.sh
#
#   K600_177_SYSROOT   sysroot directory (default build/x86_64/sysroot)
#   K600_177_WORLD     world manifest (default libc/ravenlibc/world.toml)
#   K600_177_PACKAGES  frozen package inputs
#   K600_177_OUT       work tree (default /tmp/opencode/k600-177/out)
#   K600_177_RESULTS   result rows (default /tmp/opencode/k600-177/results)

set -u

if [ "$#" -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

arch=x86_64
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

SYSROOT=${K600_177_SYSROOT:-$root/build/$arch/sysroot}
WORLD=${K600_177_WORLD:-$root/libc/ravenlibc/world.toml}
PACKAGES=${K600_177_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
OUT=${K600_177_OUT:-/tmp/opencode/k600-177/out}
RESULTS=${K600_177_RESULTS:-/tmp/opencode/k600-177/results}
CARGO=${K600_177_CARGO:-cargo}

for path in "$SYSROOT" "$WORLD" "$PACKAGES/brush/package.toml"; do
    if [ ! -e "$path" ]; then
        echo "K600-177: missing required input $path" >&2
        exit 2
    fi
done

mkdir -p "$OUT" "$RESULTS" || exit 2
cd "$root" || exit 2

timeout 900 "$CARGO" run -q -p libc-world -- build brush \
    --arch "$arch" --jobs 1 --host-alias linux \
    --timeout-secs 900 --world "$WORLD" --sysroot "$SYSROOT" \
    --packages "$PACKAGES" --out "$OUT" --results "$RESULTS" --keep
rc=$?
case $rc in
    0) ;;
    2|77)
        echo "K600-177: libc-world infrastructure error (exit $rc)" >&2
        exit "$rc"
        ;;
    *)
        echo "K600-177: libc-world build invocation failed (exit $rc)" >&2
        exit 1
        ;;
esac

result=$RESULTS/$arch/brush.json
if [ ! -f "$result" ]; then
    echo "K600-177: missing result $result" >&2
    exit 1
fi
status=$(sed -n 's/.*"status": *"\([^"]*\)".*/\1/p' "$result" | head -n 1)
printf 'brush\t%s\n' "$status"
cat "$result"
if [ "$status" = "built" ]; then
    exit 0
fi
exit 1
