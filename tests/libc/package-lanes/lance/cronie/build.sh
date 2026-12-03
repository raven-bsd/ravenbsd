#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-154: build exactly one named package, cronie, from the frozen package
# input and require the libc-world result row to be `built`. The package's only
# recorded gap was the shared `_obstack_begin` export (K600-207); this lane never
# rebuilds another package and never passes --all or a subset.
#
#   sh tests/libc/package-lanes/lance/cronie/build.sh
#
#   K600_154_SYSROOT   sysroot directory (default build/x86_64/sysroot)
#   K600_154_WORLD     world manifest (default libc/ravenlibc/world.toml)
#   K600_154_PACKAGES  frozen package inputs
#   K600_154_OUT       work tree (default /tmp/opencode/k600-154/lane/out)
#   K600_154_RESULTS   result rows (default /tmp/opencode/k600-154/lane/results)

set -u

arch=x86_64
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

SYSROOT=${K600_154_SYSROOT:-$root/build/$arch/sysroot}
WORLD=${K600_154_WORLD:-$root/libc/ravenlibc/world.toml}
PACKAGES=${K600_154_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
OUT=${K600_154_OUT:-/tmp/opencode/k600-154/lane/out}
RESULTS=${K600_154_RESULTS:-/tmp/opencode/k600-154/lane/results}
CARGO=${K600_154_CARGO:-cargo}

for path in "$SYSROOT" "$WORLD" "$PACKAGES/cronie/package.toml"; do
    if [ ! -e "$path" ]; then
        echo "K600-154: missing required input $path" >&2
        exit 2
    fi
done

mkdir -p "$OUT" "$RESULTS" || exit 2
cd "$root" || exit 2

timeout 900 "$CARGO" run -q -p libc-world -- build cronie \
    --arch "$arch" --jobs 1 --host-alias linux \
    --timeout-secs 900 --world "$WORLD" --sysroot "$SYSROOT" \
    --packages "$PACKAGES" --out "$OUT" --results "$RESULTS" --keep
rc=$?
case $rc in
    0) ;;
    2|77)
        echo "K600-154: libc-world infrastructure error (exit $rc)" >&2
        exit "$rc"
        ;;
    *)
        echo "K600-154: libc-world build invocation failed (exit $rc)" >&2
        exit 1
        ;;
esac

result=$RESULTS/$arch/cronie.json
if [ ! -f "$result" ]; then
    echo "K600-154: missing result $result" >&2
    exit 1
fi
status=$(sed -n 's/.*"status": *"\([^"]*\)".*/\1/p' "$result" | head -n 1)
printf 'cronie\t%s\n' "$status"
if [ "$status" = "built" ]; then
    exit 0
fi
cat "$result" >&2
exit 1
