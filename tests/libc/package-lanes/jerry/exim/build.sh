#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-179 exim lane: build exactly one named package, exim, from the frozen
# package input and require the libc-world result row to be `built`.
#
# The exim row has no world `needs`: its PCRE2 and SQLite prefixes are staged
# as prebuilt dependency inputs under the lane output, exactly as the world
# builder stages a `{dep:NAME}` prefix. The owned patch under
# tools/libc-world/patches/exim supplies Local/Makefile, the IP options layout
# and the host-side buildconfig/macro_predef generators.
#
#   sh tests/libc/package-lanes/jerry/exim/build.sh
#
#   K600_179_SYSROOT   sysroot directory (default build/x86_64/sysroot)
#   K600_179_WORLD     world manifest (default libc/ravenlibc/world.toml)
#   K600_179_PACKAGES  frozen package inputs
#   K600_179_DEPS      prebuilt dependency prefixes
#   K600_179_OUT       work tree (default /tmp/opencode/k600-179/out)
#   K600_179_RESULTS   result rows (default /tmp/opencode/k600-179/results)
#   K600_179_REFRESH   refresh the libc sysroot before the build (default 1)

set -eu

if [ "$#" -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

arch=x86_64
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

sysroot=${K600_179_SYSROOT:-$root/build/$arch/sysroot}
world=${K600_179_WORLD:-$root/libc/ravenlibc/world.toml}
packages=${K600_179_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
deps=${K600_179_DEPS:-/media/bo/Rustworx/work/k600-build}
out=${K600_179_OUT:-/tmp/opencode/k600-179/out}
results=${K600_179_RESULTS:-/tmp/opencode/k600-179/results}
refresh=${K600_179_REFRESH:-1}

for path in "$world" "$packages/exim/package.toml"; do
    if [ ! -e "$path" ]; then
        echo "K600-179: missing required input $path" >&2
        exit 2
    fi
done

mkdir -p "$out/$arch" "$results" || exit 2
cd "$root" || exit 2

if [ "$refresh" = 1 ]; then
    timeout 300 cargo xtask libc-pack --arch "$arch" || {
        rc=$?
        echo "K600-179: libc-pack failed (exit $rc)" >&2
        exit 2
    }
    timeout 120 cargo xtask libc-link --arch "$arch" || {
        rc=$?
        echo "K600-179: libc-link failed (exit $rc)" >&2
        exit 2
    }
fi

test -d "$sysroot" || {
    echo "K600-179: missing sysroot $sysroot" >&2
    exit 2
}

for need in pcre2 sqlite; do
    if [ ! -d "$out/$arch/$need/dest" ]; then
        test -d "$deps/$arch/$need/dest" || {
            echo "K600-179: missing prebuilt dependency $deps/$arch/$need/dest" >&2
            exit 2
        }
        mkdir -p "$out/$arch/$need"
        cp -R "$deps/$arch/$need/dest" "$out/$arch/$need/dest"
    fi
done

log=$out/exim-build.log
timeout 900 cargo run -q -p libc-world -- build exim \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs 900 \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-179: libc-world infrastructure error for exim (exit $rc):" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$results/$arch/exim.json
if [ ! -f "$result" ]; then
    echo "K600-179: missing result $result" >&2
    exit 1
fi
status=$(sed -n 's/.*"status": *"\([^"]*\)".*/\1/p' "$result" | head -n 1)
printf 'exim\t%s\n' "$status"
cat "$result"
if [ "$status" = built ]; then
    exit 0
fi
exit 1
