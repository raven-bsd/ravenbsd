#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-178 etcd lane. Builds exactly one named package per invocation and exits
# 0 only when the etcd result is status=built. No other package is built or
# rebuilt by this lane.

set -eu

if [ "$#" -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../.." && pwd)
cd "$root"

arch=${K600_178_ARCH:-x86_64}
packages=${K600_178_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
world=${K600_178_WORLD:-libc/ravenlibc/world.toml}
sysroot=${K600_178_SYSROOT:-build/$arch/sysroot}
out=${K600_178_OUT:-/tmp/opencode/k600-178/out}
results=${K600_178_RESULTS:-/tmp/opencode/k600-178/results}

test -f "$packages/etcd/package.toml" || {
    echo "K600-178: missing etcd package input under $packages" >&2
    exit 2
}

timeout 900 cargo run -q -p libc-world -- build etcd \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs 900 \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep

result=$results/$arch/etcd.json
if [ ! -f "$result" ]; then
    echo "K600-178: missing package result $result" >&2
    exit 1
fi
if ! grep -q '"status":"built"' "$result"; then
    echo "K600-178: etcd is not built" >&2
    cat "$result" >&2
    exit 1
fi

cat "$result"
