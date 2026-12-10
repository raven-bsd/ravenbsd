#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-76 probe: CPU_COUNT expands to __sched_cpucount. The symbol is declared
# in <sched.h> and must be linkable from libc.a; without it a consumer of
# libuv's uv_available_parallelism fails at link.
#
# Usage: sh probe-sched-cpucount.sh
#
# K600_LANE_OUT selects the private build tree holding bin/raven-cc.
# K600_LANE_SYSROOT selects the sysroot whose libc.a is probed.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
out=${K600_LANE_OUT:-/media/bo/Rustworx/work/k600-build-steve}
sysroot=${K600_LANE_SYSROOT:-$root/build/x86_64/sysroot}
cc=$out/x86_64/bin/raven-cc

if [ ! -x "$cc" ]; then
    echo "probe-sched-cpucount: missing compiler $cc" >&2
    exit 2
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

cat > "$tmp/probe.c" <<'EOF'
#include <sched.h>

int main(void)
{
    cpu_set_t set;

    CPU_ZERO(&set);
    CPU_SET(0, &set);
    return CPU_COUNT(&set) == 1 ? 0 : 1;
}
EOF

"$cc" --sysroot="$sysroot" "$tmp/probe.c" -o "$tmp/probe"
echo "probe-sched-cpucount: ok"
