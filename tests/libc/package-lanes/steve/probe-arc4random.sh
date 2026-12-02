#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-77 probe: the public BSD arc4random family must be linkable from libc.a.
# libsodium uses arc4random and arc4random_uniform; libressl also uses the same
# family. The probe exercises all three entry points.
#
# Usage: sh probe-arc4random.sh
#
# K600_LANE_OUT selects the private build tree holding bin/raven-cc.
# K600_LANE_SYSROOT selects the sysroot whose libc.a is probed.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
out=${K600_LANE_OUT:-/media/bo/Rustworx/work/k600-build-steve}
sysroot=${K600_LANE_SYSROOT:-$root/build/x86_64/sysroot}
cc=$out/x86_64/bin/raven-cc

if [ ! -x "$cc" ]; then
    echo "probe-arc4random: missing compiler $cc" >&2
    exit 2
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

cat > "$tmp/probe.c" <<'EOF'
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>

int main(void)
{
    unsigned char buffer[32];
    uint32_t value;

    value = arc4random();
    arc4random_buf(buffer, sizeof buffer);
    value ^= arc4random_uniform(2);
    (void)value;
    (void)buffer;
    return 0;
}
EOF

"$cc" --sysroot="$sysroot" "$tmp/probe.c" -o "$tmp/probe"
echo "probe-arc4random: ok"
