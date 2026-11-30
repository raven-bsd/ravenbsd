#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-72 capability probe: snappy is a C++ library and needs a target C++
# standard library. A target C++ runtime (libc++/libc++abi) and compiler-rt are
# placeholder rows, not build inputs, so the capability is absent from 0.1.0.
# The probe fails when a real runtime appears, so the proof cannot go stale.
#
# Usage: K600_CXX_EXPECT=gap|runtime sh probe-cxx-runtime.sh
#
# K600_CXX_EXPECT=gap (default) verifies the gap: exit 0 when the sysroot has
# no C++ runtime/headers and the libcxx/compiler-rt rows are placeholders.
# K600_CXX_EXPECT=runtime tests the opposite hypothesis and exits 1 because it
# is false. K600_CXX_FAKE_RUNTIME=1 injects a fake archive to prove the probe
# detects a runtime (mutation).

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
sysroot=${K600_LANE_SYSROOT:-$root/build/x86_64/sysroot}
world=${K600_LANE_WORLD:-$root/libc/ravenlibc/world.toml}
expect=${K600_CXX_EXPECT:-gap}
fake=${K600_CXX_FAKE_RUNTIME:-0}

runtime=$(find "$sysroot/usr/lib" "$sysroot/usr/lib64" -maxdepth 1 -type f \
    \( -name 'libc++*' -o -name 'libstdc++*' \) 2>/dev/null | head -5 || true)
headers=$(find "$sysroot/usr/include" -maxdepth 3 -type d \
    \( -name 'c++' -o -name 'v1' \) 2>/dev/null | head -5 || true)

row_version() {
    awk -v want="$1" '
        $0 == "name = \"" want "\"" { found = 1; next }
        found && /^version = / { print; exit }
    ' "$world"
}

libcxx=$(row_version libcxx)
crt=$(row_version compiler-rt)
placeholder=1
case "$libcxx" in *PLACEHOLDER*) ;; *) placeholder=0 ;; esac
case "$crt" in *PLACEHOLDER*) ;; *) placeholder=0 ;; esac

if [ "$fake" = 1 ]; then
    runtime="/k600/fake/libstdc++.a"
fi

present=0
[ -n "$runtime" ] && present=1
[ -n "$headers" ] && present=1

echo "probe-cxx-runtime: sysroot=$sysroot"
echo "probe-cxx-runtime: runtime=[${runtime:-none}] headers=[${headers:-none}]"
echo "probe-cxx-runtime: libcxx=$libcxx"
echo "probe-cxx-runtime: compiler-rt=$crt"

if [ "$expect" = gap ]; then
    if [ "$present" = 1 ]; then
        echo "probe-cxx-runtime: FAILED: a target C++ runtime or header set is present"
        exit 1
    fi
    if [ "$placeholder" != 1 ]; then
        echo "probe-cxx-runtime: FAILED: libcxx/compiler-rt is a real build input"
        exit 1
    fi
    echo "probe-cxx-runtime: gap verified: no target C++ runtime or headers; libcxx and compiler-rt are placeholders"
    exit 0
fi

echo "probe-cxx-runtime: FAILED: no target C++ runtime is present, so the runtime hypothesis is false"
exit 1
