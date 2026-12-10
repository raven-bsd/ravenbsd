#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-153: build exactly the compiler-rt package against this checkout's
# x86-64 sysroot and require the package result to be `built`.
#
# Usage: sh tests/libc/package-lanes/jorge/compiler-rt/build.sh

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../.." && pwd)
packages=${K600_153_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
out=${K600_153_OUT:-/tmp/opencode/k600-153/out}
results=${K600_153_RESULTS:-/tmp/opencode/k600-153/results}
arch=${K600_153_ARCH:-x86_64}

cd "$root"

cargo xtask libc-pack --arch "$arch" >/dev/null
cargo run -q -p libc-world -- build compiler-rt \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs 900 \
    --world libc/ravenlibc/world.toml \
    --sysroot "build/$arch/sysroot" \
    --packages "$packages" \
    --out "$out" \
    --results "$results" \
    --keep

status=$(sed -n 's/.*"status":"\([^"]*\)".*/\1/p' "$results/$arch/compiler-rt.json")
echo "compiler-rt: $status"
test "$status" = built
