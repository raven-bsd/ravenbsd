#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-170 xfsprogs lane. Builds exactly one named package per invocation and
# exits 0 only when the xfsprogs result is status=built. The row's declared
# libinih, liburcu and e2fsprogs dependencies must already be staged under the
# out tree; this lane never rebuilds them.

set -eu

if [ "$#" -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../.." && pwd)
cd "$root"

arch=${K600_170_ARCH:-x86_64}
packages=${K600_170_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
world=${K600_170_WORLD:-libc/ravenlibc/world.toml}
sysroot=${K600_170_SYSROOT:-build/$arch/sysroot}
out=${K600_170_OUT:-/tmp/opencode/k600-170/out}
results=${K600_170_RESULTS:-/tmp/opencode/k600-170/results}

test -f "$packages/xfsprogs/package.toml" || {
    echo "K600-170: missing xfsprogs package input under $packages" >&2
    exit 2
}
for dep in e2fsprogs libinih liburcu; do
    if [ ! -d "$out/$arch/$dep/dest" ]; then
        echo "K600-170: declared dependency $dep is not staged under $out/$arch" >&2
        exit 2
    fi
done

timeout 900 cargo run -q -p libc-world -- build xfsprogs \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs 900 \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep

result=$results/$arch/xfsprogs.json
if [ ! -f "$result" ]; then
    echo "K600-170: missing package result $result" >&2
    exit 1
fi
if ! grep -q '"status":"built"' "$result"; then
    echo "K600-170: xfsprogs is not built" >&2
    cat "$result" >&2
    exit 1
fi

cat "$result"
