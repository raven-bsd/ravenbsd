#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-172 apk-tools lane: build exactly one named package, apk-tools, from the
# frozen package input and require the libc-world result row to be `built` with
# the apk program and libapk installed under the package destination.
#
# The owned patch under tools/libc-world/patches/apk-tools teaches the Make
# build the Raven portability facts (no memfd_create wrapper, no ENODATA, no
# scdoc, no Lua interpreter, no zstd, wrapper CC) and keeps the build to the
# ONE named package; the shared libc gap it needs (fgetpwent/fgetgrent over a
# caller FILE) lives in libc/ravenlibc. This lane never passes --all, a subset
# or a second package name.
#
#   sh tests/libc/package-lanes/jerry/apk-tools/build.sh
#
#   K600_172_SYSROOT   sysroot directory (default build/x86_64/sysroot)
#   K600_172_WORLD     world manifest (default libc/ravenlibc/world.toml)
#   K600_172_PACKAGES  frozen package inputs
#   K600_172_DEPS      prebuilt dependency prefixes
#   K600_172_OUT       work tree (default /tmp/opencode/k600-172/out)
#   K600_172_RESULTS   result rows (default /tmp/opencode/k600-172/results)
#   K600_172_REFRESH   repack/relink the libc sysroot first (default 1)

set -u

if [ "$#" -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

arch=x86_64
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

sysroot=${K600_172_SYSROOT:-$root/build/$arch/sysroot}
world=${K600_172_WORLD:-$root/libc/ravenlibc/world.toml}
packages=${K600_172_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
deps=${K600_172_DEPS:-/media/bo/Rustworx/work/k600-build}
out=${K600_172_OUT:-/tmp/opencode/k600-172/out}
results=${K600_172_RESULTS:-/tmp/opencode/k600-172/results}
refresh=${K600_172_REFRESH:-1}

for path in "$world" "$packages/apk-tools/package.toml" \
    "$packages/apk-tools/apk-tools-v3.0.8.tar.gz"; do
    if [ ! -e "$path" ]; then
        echo "K600-172: missing required input $path" >&2
        exit 2
    fi
done

mkdir -p "$out/$arch" "$results" || exit 2
cd "$root" || exit 2

if [ "$refresh" = 1 ]; then
    timeout 300 cargo xtask libc-pack --arch "$arch" || {
        rc=$?
        echo "K600-172: libc-pack failed (exit $rc)" >&2
        exit 2
    }
    timeout 180 cargo xtask libc-link --arch "$arch" || {
        rc=$?
        echo "K600-172: libc-link failed (exit $rc)" >&2
        exit 2
    }
fi

test -d "$sysroot" || {
    echo "K600-172: missing sysroot $sysroot" >&2
    exit 2
}

# The dependency prefixes are shared inputs built by the wave; this lane never
# rebuilds another package. A missing input is an infrastructure error.
for need in zlib openssl lua; do
    if [ ! -d "$out/$arch/$need/dest" ]; then
        test -d "$deps/$arch/$need/dest" || {
            echo "K600-172: missing prebuilt dependency $deps/$arch/$need/dest" >&2
            exit 2
        }
        mkdir -p "$out/$arch/$need"
        cp -R "$deps/$arch/$need/dest" "$out/$arch/$need/dest"
    fi
done

log=$out/apk-tools-build.log
timeout 900 cargo run -q -p libc-world -- build apk-tools \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs 900 \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-172: libc-world infrastructure error for apk-tools (exit $rc):" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$results/$arch/apk-tools.json
if [ ! -f "$result" ]; then
    echo "K600-172: missing result $result" >&2
    exit 1
fi
status=$(sed -n 's/.*"status": *"\([^"]*\)".*/\1/p' "$result" | head -n 1)
printf 'apk-tools\t%s\n' "$status"
cat "$result"
if [ "$status" != built ]; then
    exit 1
fi

for path in sbin/apk lib/libapk.so.3.0.0 lib/libapk.a; do
    if [ ! -e "$out/$arch/apk-tools/dest/$path" ]; then
        echo "K600-172: missing installed artifact $path" >&2
        exit 1
    fi
done
exit 0
