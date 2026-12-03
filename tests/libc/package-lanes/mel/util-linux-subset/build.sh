#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-203 util-linux-subset lane: build exactly one named package,
# util-linux-subset, from the frozen package input and require the libc-world
# result row to be `built` with the four programs named by the libc oracle:
# getopt, hexdump, column and uuidgen. The owned patches under
# tools/libc-world/patches/util-linux-subset close the target header and
# configure gaps; this lane never rebuilds another package and never passes
# --all, a subset or a second package name.
#
#   sh tests/libc/package-lanes/mel/util-linux-subset/build.sh
#
#   K600_203_SYSROOT   sysroot directory (default build/x86_64/sysroot)
#   K600_203_WORLD     world manifest (default libc/ravenlibc/world.toml)
#   K600_203_PACKAGES  frozen package inputs
#   K600_203_OUT       work tree (default /tmp/opencode/k600-203/out)
#   K600_203_RESULTS   result rows (default /tmp/opencode/k600-203/results)

set -u

if [ "$#" -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

arch=x86_64
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

SYSROOT=${K600_203_SYSROOT:-$root/build/$arch/sysroot}
WORLD=${K600_203_WORLD:-$root/libc/ravenlibc/world.toml}
PACKAGES=${K600_203_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
OUT=${K600_203_OUT:-/tmp/opencode/k600-203/out}
RESULTS=${K600_203_RESULTS:-/tmp/opencode/k600-203/results}
CARGO=${K600_203_CARGO:-cargo}

for path in "$SYSROOT" "$WORLD" "$PACKAGES/util-linux-subset/package.toml" \
    "$PACKAGES/util-linux-subset/util-linux-2.42.4.tar.xz"; do
    if [ ! -e "$path" ]; then
        echo "K600-203: missing required input $path" >&2
        exit 2
    fi
done

mkdir -p "$OUT" "$RESULTS" || exit 2
cd "$root" || exit 2

timeout 900 "$CARGO" run -q -p libc-world -- build util-linux-subset \
    --arch "$arch" --jobs 1 --host-alias linux \
    --timeout-secs 900 --world "$WORLD" --sysroot "$SYSROOT" \
    --packages "$PACKAGES" --out "$OUT" --results "$RESULTS" --keep
rc=$?
case $rc in
    0) ;;
    2|77)
        echo "K600-203: libc-world infrastructure error (exit $rc)" >&2
        exit "$rc"
        ;;
    *)
        echo "K600-203: libc-world build invocation failed (exit $rc)" >&2
        exit 1
        ;;
esac

result=$RESULTS/$arch/util-linux-subset.json
if [ ! -f "$result" ]; then
    echo "K600-203: missing result $result" >&2
    exit 1
fi
status=$(sed -n 's/.*"status": *"\([^"]*\)".*/\1/p' "$result" | head -n 1)
printf 'util-linux-subset\t%s\n' "$status"
cat "$result"
if [ "$status" != "built" ]; then
    exit 1
fi

for program in getopt hexdump column uuidgen; do
    if [ ! -x "$OUT/$arch/util-linux-subset/dest/usr/bin/$program" ]; then
        echo "K600-203: missing subset program $program" >&2
        exit 1
    fi
done
exit 0
