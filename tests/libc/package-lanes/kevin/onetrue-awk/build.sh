#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build exactly one named K600 package (onetrue-awk) against this checkout's
# x86-64 sysroot and fail unless its result row is `built`.
#
# Usage: sh tests/libc/package-lanes/kevin/onetrue-awk/build.sh
# K600_ONETRUE_AWK_WORLD selects the world file (default: libc/ravenlibc/world.toml).
# K600_ONETRUE_AWK_TIMEOUT_SECS bounds each build step (default: 900).

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../.." && pwd)
packages=${K600_LANE_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
out=${K600_LANE_OUT:-/tmp/opencode/k600-164/out}
results=${K600_LANE_RESULTS:-/tmp/opencode/k600-164/results}
world=${K600_ONETRUE_AWK_WORLD:-libc/ravenlibc/world.toml}
timeout_secs=${K600_ONETRUE_AWK_TIMEOUT_SECS:-900}

cd "$root"

cargo run -q -p libc-world -- build onetrue-awk \
    --arch x86_64 --jobs 1 --host-alias linux \
    --timeout-secs "$timeout_secs" \
    --world "$world" \
    --sysroot build/x86_64/sysroot \
    --packages "$packages" \
    --out "$out" \
    --results "$results" \
    --keep

status=$(python3 - "$results/x86_64/onetrue-awk.json" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    print(json.load(handle)["status"])
PY
)
echo "onetrue-awk: $status"
test "$status" = built
