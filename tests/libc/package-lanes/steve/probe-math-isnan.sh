#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Header contract probe for K600-68: a package that does not detect a
# declared isnan (for example json-c's math_compat.h with HAVE_DECL_ISNAN
# unset) defines its own fallback macro after including <math.h>. Under a
# pre-C99 environment <math.h> must expose the SUSv2 function declaration,
# not a macro, exactly as FreeBSD and NetBSD do. A redefinition here is the
# json-c build failure.
#
# Usage: sh probe-math-isnan.sh
#
# K600_LANE_OUT selects the private build tree holding bin/raven-cc.
# K600_LANE_SYSROOT selects the sysroot whose installed <math.h> is probed.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
out=${K600_LANE_OUT:-/media/bo/Rustworx/work/k600-build-steve}
sysroot=${K600_LANE_SYSROOT:-$root/build/x86_64/sysroot}
cc=$out/x86_64/bin/raven-cc

if [ ! -x "$cc" ]; then
    echo "probe-math-isnan: missing compiler $cc" >&2
    exit 2
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

cat > "$tmp/probe.c" <<'EOF'
#include <math.h>

#ifndef HAVE_DECL_ISNAN
#define isnan(x) ((x) != (x))
#endif

int main(void)
{
    double x = 0.0;
    return isnan(x);
}
EOF

"$cc" --sysroot="$sysroot" -std=c89 -Werror -Wmacro-redefined \
    -c "$tmp/probe.c" -o "$tmp/probe.o"
echo "probe-math-isnan: ok"
