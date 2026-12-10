#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Header probe for tcpdump's print-bgp.c: the host-name buffer length is the
# FreeBSD <sys/param.h> MAXHOSTNAMELEN value (256).
#
# Usage: sh tests/libc/package-lanes/steve/probe-tcpdump-headers.sh

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
resource=$(clang -print-resource-dir)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cat >"$work/probe.c" <<'EOF'
#include <sys/param.h>

_Static_assert(MAXHOSTNAMELEN == 256,
    "MAXHOSTNAMELEN must keep the FreeBSD donor value 256");

int main(void)
{
	char host[MAXHOSTNAMELEN];

	return (int)sizeof(host);
}
EOF

clang --target=x86_64-unknown-ravenbsd -nostdinc \
    -isystem "$resource/include" \
    -isystem "$root/libc/ravenlibc/arch/x86_64/include" \
    -isystem "$root/libc/ravenlibc/include" \
    -D__ravenbsd__=1 -D__linux__=1 -D__unix__=1 -D__unix=1 \
    -fsyntax-only -Werror -x c "$work/probe.c"
echo "tcpdump header probe: ok"
