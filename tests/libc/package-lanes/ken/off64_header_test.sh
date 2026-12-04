#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K637: <sys/types.h> must expose off64_t as a real 64-bit typedef without
# requiring _LARGEFILE64_SOURCE. A macro alias collides with a gnulib consumer
# that typedefs off64_t itself (wget lib/sys/types.h), which is the red this
# test keeps green.
#
#   sh tests/libc/package-lanes/ken/off64_header_test.sh [sysroot]

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../.." && pwd)
sysroot=${1:-$root/build/x86_64/sysroot}
clang=${RAVEN_CLANG:-clang}

if [ ! -d "$sysroot/usr/include" ]; then
    echo "K637: missing sysroot headers under $sysroot" >&2
    exit 2
fi
if ! command -v "$clang" >/dev/null 2>&1; then
    echo "K637: missing compiler '$clang'" >&2
    exit 2
fi

tmp=$(mktemp -d "${TMPDIR:-/tmp}/k637-off64.XXXXXX") || exit 2
trap 'rm -rf "$tmp"' EXIT INT TERM

cat >"$tmp/probe.c" <<'EOF'
#include <sys/types.h>
#include <stdio.h>
#include <sys/uio.h>

#ifdef off64_t
#error "off64_t must be a typedef, not a macro"
#endif

_Static_assert(sizeof(off64_t) == 8, "off64_t must be 64-bit");

int k637_off64_probe(void)
{
	off64_t value = 0;

	return (int)value;
}
EOF

if ! "$clang" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
    -Werror -c -o "$tmp/probe.o" "$tmp/probe.c" >"$tmp/clang.log" 2>&1; then
    echo "K637: off64_t header probe failed:" >&2
    cat "$tmp/clang.log" >&2
    exit 1
fi

echo "K637: off64_t header probe passed (real 64-bit typedef, no macro)"
