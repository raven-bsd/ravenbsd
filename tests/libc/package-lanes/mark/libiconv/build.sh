#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-188 libiconv lane: build exactly the frozen libiconv 1.18 package input
# against this checkout's x86-64 sysroot and require the package result to be
# `built`. The invocation selects one named package and never --all, a subset
# or a second package.
#
# Usage: sh tests/libc/package-lanes/mark/libiconv/build.sh

set -eu

if [ "$#" -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../.." && pwd)
arch=${K600_188_ARCH:-x86_64}
packages=${K600_188_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
out=${K600_188_OUT:-/tmp/opencode/k600-188/out}
results=${K600_188_RESULTS:-/tmp/opencode/k600-188/results}

cd "$root"

if [ ! -d "build/$arch/sysroot" ]; then
    echo "K600-188: missing build/$arch/sysroot; run cargo xtask libc-pack --arch $arch" >&2
    exit 2
fi

timeout 900 cargo run -q -p libc-world -- build libiconv \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs 900 \
    --world libc/ravenlibc/world.toml \
    --sysroot "build/$arch/sysroot" \
    --packages "$packages" \
    --out "$out" \
    --results "$results" \
    --keep

result=$results/$arch/libiconv.json
if [ ! -f "$result" ]; then
    echo "K600-188: missing package result $result" >&2
    exit 1
fi

status=$(sed -n 's/.*"status":"\([^"]*\)".*/\1/p' "$result" | head -n 1)
echo "libiconv: $status"
if [ "$status" != "built" ]; then
    cat "$result" >&2
    exit 1
fi
