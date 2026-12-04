#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-122 math ABI gate: boot the release image, run the probe, and require
# MATH_ABI=PASS in the serial.  A FAIL line is a real test failure (exit 1),
# not a timeout.
#
# Usage: sh tests/libc/package-lanes/steve/math-abi-probe/run.sh [log]
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../.." && pwd)
log=${1:-$root/tests/libc/package-lanes/steve/math-abi-probe/work/serial.log}
cd "$root"

mkdir -p "$(dirname "$log")"
sh tests/libc/package-lanes/steve/math-abi-probe/build.sh

cargo xtask qtest --case tests/libc/package-lanes/steve/math-abi-probe/probe.toml --arch x86_64 \
    >"$log" 2>&1 || true
serial=$root/build/qtest/k600-122-math-abi-probe.log
if grep -q '^MATH_ABI=PASS$' "$log" || { [ -f "$serial" ] && grep -q '^MATH_ABI=PASS$' "$serial"; }; then
    echo "math-abi-probe: PASS"
    exit 0
fi
echo "math-abi-probe: FAIL" >&2
grep -h '^CHECK ' "$log" "$serial" 2>/dev/null || true
exit 1
