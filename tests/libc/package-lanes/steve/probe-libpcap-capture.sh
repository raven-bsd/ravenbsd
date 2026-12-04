#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Header probe for libpcap's Linux capture path: fad-getad.c uses
# sizeof(struct sockaddr_dl) for the AF_LINK case after including
# <ifaddrs.h> and <net/if.h>, so the link-level record must be visible there.
#
# Usage: sh tests/libc/package-lanes/steve/probe-libpcap-capture.sh

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
resource=$(clang -print-resource-dir)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cat >"$work/probe.c" <<'EOF'
#define _GNU_SOURCE
#include <sys/types.h>
#include <sys/socket.h>
#include <netinet/in.h>
#include <net/if.h>
#include <ifaddrs.h>

#ifdef AF_LINK
static size_t probe_link_len(void)
{
	return sizeof(struct sockaddr_dl);
}
#else
#error "the Raven BSD socket surface must expose AF_LINK"
#endif

int main(void)
{
	return (int)probe_link_len();
}
EOF

clang --target=x86_64-unknown-ravenbsd -nostdinc \
    -isystem "$resource/include" \
    -isystem "$root/libc/ravenlibc/arch/x86_64/include" \
    -isystem "$root/libc/ravenlibc/include" \
    -D__ravenbsd__=1 -D__linux__=1 -D__unix__=1 -D__unix=1 \
    -fsyntax-only -Werror -x c "$work/probe.c"
echo "libpcap capture probe: ok"
