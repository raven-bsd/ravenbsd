#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Regression test for the duplicate bison recipe in onetrue-awk's makefile.
# The rule declares the recipe for both awkgram.tab.c and awkgram.tab.h, so GNU
# make runs bison once per target: two concurrent writers truncate and rewrite
# the same generated files while the parallel compiles read them, which is the
# rev483 clang frontend exit 135 on awkgram.tab.o. The single-writer makefile
# generates the parser once; this test builds the package and requires both the
# `built` row and exactly one bison invocation in the printed recipe.
#
# Usage: sh tests/libc/package-lanes/kevin/onetrue-awk/race.sh

set -eu

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$dir/../../../../.." && pwd)
packages=${K600_LANE_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
out=${K600_LANE_OUT:-/tmp/opencode/k600-164/race/out}
results=${K600_LANE_RESULTS:-/tmp/opencode/k600-164/race/results}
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
count=$(make -C "$out/x86_64/onetrue-awk/src" -n -B a.out \
    CC="$out/x86_64/bin/raven-cc" 2>/dev/null | grep -c '^bison ' || true)
echo "onetrue-awk: $status, bison invocations: $count"
test "$status" = built
test "$count" -eq 1
