#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-175: build exactly one named package, bc-dc, from the frozen package
# input and require the libc-world result row to be `built`. The package needs
# the row's PIC flags for the dynamic link and the host-built libmath generator;
# this lane never rebuilds another package and never passes --all or a subset.
#
#   sh tests/libc/package-lanes/mel/bc-dc/build.sh
#
#   K600_175_SYSROOT   sysroot directory (default build/x86_64/sysroot)
#   K600_175_WORLD     world manifest (default libc/ravenlibc/world.toml)
#   K600_175_PACKAGES  frozen package inputs
#   K600_175_OUT       work tree (default /tmp/opencode/k600-175/lane/out)
#   K600_175_RESULTS   result rows (default /tmp/opencode/k600-175/lane/results)

set -u

arch=x86_64
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

SYSROOT=${K600_175_SYSROOT:-$root/build/$arch/sysroot}
WORLD=${K600_175_WORLD:-$root/libc/ravenlibc/world.toml}
PACKAGES=${K600_175_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
OUT=${K600_175_OUT:-/tmp/opencode/k600-175/lane/out}
RESULTS=${K600_175_RESULTS:-/tmp/opencode/k600-175/lane/results}
CARGO=${K600_175_CARGO:-cargo}

for path in "$SYSROOT" "$WORLD" "$PACKAGES/bc-dc/package.toml"; do
    if [ ! -e "$path" ]; then
        echo "K600-175: missing required input $path" >&2
        exit 2
    fi
done

mkdir -p "$OUT" "$RESULTS" || exit 2
cd "$root" || exit 2

timeout 900 "$CARGO" run -q -p libc-world -- build bc-dc \
    --arch "$arch" --jobs 1 --host-alias linux \
    --timeout-secs 900 --world "$WORLD" --sysroot "$SYSROOT" \
    --packages "$PACKAGES" --out "$OUT" --results "$RESULTS" --keep
rc=$?
case $rc in
    0) ;;
    2|77)
        echo "K600-175: libc-world infrastructure error (exit $rc)" >&2
        exit "$rc"
        ;;
    *)
        echo "K600-175: libc-world build invocation failed (exit $rc)" >&2
        exit 1
        ;;
esac

result=$RESULTS/$arch/bc-dc.json
if [ ! -f "$result" ]; then
    echo "K600-175: missing result $result" >&2
    exit 1
fi
status=$(sed -n 's/.*"status": *"\([^"]*\)".*/\1/p' "$result" | head -n 1)
printf 'bc-dc\t%s\n' "$status"
cat "$result"
if [ "$status" = "built" ]; then
    exit 0
fi
exit 1
