#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-158 icu lane. Builds exactly one named package per invocation and
# exits 0 only when the package result is status=built. It never passes
# --all, a subset or a second package name.

set -eu

if [ "$#" -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../.." && pwd)
cd "$root"

packages=${K600_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
world=${K600_WORLD:-libc/ravenlibc/world.toml}
sysroot=${K600_SYSROOT:-build/x86_64/sysroot}
out=${K600_158_OUT:-/tmp/opencode/k600-158/lane/out}
results=${K600_158_RESULTS:-/tmp/opencode/k600-158/lane/results}

mkdir -p "$out" "$results"

timeout 900 cargo run -q -p libc-world -- build icu \
    --arch x86_64 --jobs 1 --host-alias linux --timeout-secs 900 \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep

result=$results/x86_64/icu.json
if [ ! -f "$result" ]; then
    echo "K600-158: missing package result $result" >&2
    exit 1
fi
if ! grep -q '"status":"built"' "$result"; then
    echo "K600-158: icu is not built" >&2
    cat "$result" >&2
    exit 1
fi

cat "$result"
