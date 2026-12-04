#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-159 iproute2 lane. Builds exactly one named package per invocation and
# exits 0 only when the iproute2 result is status=built. No other package is
# built or rebuilt by this lane.

set -eu

if [ "$#" -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../.." && pwd)
cd "$root"

arch=${K600_159_ARCH:-x86_64}
packages=${K600_159_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
world=${K600_159_WORLD:-libc/ravenlibc/world.toml}
sysroot=${K600_159_SYSROOT:-build/$arch/sysroot}
out=${K600_159_OUT:-/tmp/opencode/k600-159/out}
results=${K600_159_RESULTS:-/tmp/opencode/k600-159/results}

test -f "$packages/iproute2/package.toml" || {
    echo "K600-159: missing iproute2 package input under $packages" >&2
    exit 2
}

timeout 900 cargo run -q -p libc-world -- build iproute2 \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs 900 \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep

result=$results/$arch/iproute2.json
if [ ! -f "$result" ]; then
    echo "K600-159: missing package result $result" >&2
    exit 1
fi
if ! grep -q '"status":"built"' "$result"; then
    echo "K600-159: iproute2 is not built" >&2
    cat "$result" >&2
    exit 1
fi

cat "$result"
