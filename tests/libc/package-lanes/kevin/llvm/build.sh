#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build exactly one named K600 package (llvm) against this checkout's x86-64
# sysroot and fail unless its result row is `built`.
#
# Usage: sh tests/libc/package-lanes/kevin/llvm/build.sh
# K600_LLVM_WORLD selects the world file (default: libc/ravenlibc/world.toml).
# K600_LLVM_LINK selects the wrapper link mode (default: static), matching the
# ticket acceptance command. K600_LLVM_TIMEOUT_SECS bounds each build step.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../.." && pwd)
packages=${K600_LANE_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
out=${K600_LANE_OUT:-/tmp/opencode/k600-160/out}
results=${K600_LANE_RESULTS:-/tmp/opencode/k600-160/results}
world=${K600_LLVM_WORLD:-libc/ravenlibc/world.toml}
link=${K600_LLVM_LINK:-static}
timeout_secs=${K600_LLVM_TIMEOUT_SECS:-2400}

cd "$root"

# The LLVM build needs the pinned native LLVM 19 tools for tablegen; the lane
# helper has already installed them for the package waves.
LLVM_NATIVE_TOOL_DIR=${LLVM_NATIVE_TOOL_DIR:-/media/bo/Rustworx/work/k600-build/host-llvm/19.1.7/bin}
LLVM_CONFIG=${LLVM_CONFIG:-$LLVM_NATIVE_TOOL_DIR/llvm-config}
export LLVM_NATIVE_TOOL_DIR LLVM_CONFIG

cargo xtask libc-pack --arch x86_64 >/dev/null
cargo run -q -p libc-world -- build llvm \
    --arch x86_64 --jobs 1 --host-alias linux \
    --timeout-secs "$timeout_secs" \
    --link "$link" \
    --world "$world" \
    --sysroot build/x86_64/sysroot \
    --packages "$packages" \
    --out "$out" \
    --results "$results" \
    --keep

status=$(python3 - "$results/x86_64/llvm.json" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    print(json.load(handle)["status"])
PY
)
echo "llvm: $status"
test "$status" = built
