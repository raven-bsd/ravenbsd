#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-91 probe: the public BSD fmtcheck ABI must be linkable from libc.a.
# The return contract (f1 when the formats agree, f2 otherwise) is covered by
# the donor-table unit tests in fmtcheck_ut.rs; this probe pins the C symbol.
#
# Usage: sh probe-fmtcheck.sh
#
# K600_LANE_OUT selects the private build tree holding bin/raven-cc.
# K600_LANE_SYSROOT selects the sysroot whose libc.a is probed.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
out=${K600_LANE_OUT:-/media/bo/Rustworx/work/k600-build-steve}
sysroot=${K600_LANE_SYSROOT:-$root/build/x86_64/sysroot}
cc=$out/x86_64/bin/raven-cc

if [ ! -x "$cc" ]; then
    echo "probe-fmtcheck: missing compiler $cc" >&2
    exit 2
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

cat > "$tmp/probe.c" <<'EOF'
#include <stddef.h>

const char *fmtcheck(const char *, const char *);

int main(void)
{
    const char *same = fmtcheck("%d", "%d");
    const char *different = fmtcheck("%d", "%s");

    return (same == NULL || different == NULL);
}
EOF

"$cc" --sysroot="$sysroot" "$tmp/probe.c" -o "$tmp/probe"
echo "probe-fmtcheck: ok"
