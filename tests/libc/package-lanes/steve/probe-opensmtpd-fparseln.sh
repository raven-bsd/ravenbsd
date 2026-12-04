#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Header probe for opensmtpd's aliases.c: <util.h> must declare the exported
# fparseln(3) and its FPARSELN_* flags after <stdio.h>.
#
# Usage: sh tests/libc/package-lanes/steve/probe-opensmtpd-fparseln.sh

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
resource=$(clang -print-resource-dir)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cat >"$work/probe.c" <<'EOF'
#include <stdio.h>
#include <resolv.h>
#include <unistd.h>
#include <util.h>

_Static_assert(FPARSELN_UNESCESC == 0x01, "FPARSELN_UNESCESC must keep 0x01");
_Static_assert(FPARSELN_UNESCALL == 0x0f, "FPARSELN_UNESCALL must keep 0x0f");

static char *(*probe_parse)(FILE *, size_t *, size_t *, const char *, int) = fparseln;
static int (*probe_checkpass)(const char *, const char *) = crypt_checkpass;
static int (*probe_pidfile)(const char *) = pidfile;
static int (*probe_b64_pton)(const char *, unsigned char *, size_t) = b64_pton;

int main(void)
{
	return (probe_parse == 0) || (probe_checkpass == 0) ||
	       (probe_pidfile == 0) || (probe_b64_pton == 0);
}
EOF

clang --target=x86_64-unknown-ravenbsd -nostdinc \
    -isystem "$resource/include" \
    -isystem "$root/libc/ravenlibc/arch/x86_64/include" \
    -isystem "$root/libc/ravenlibc/include" \
    -D__ravenbsd__=1 -D__linux__=1 -D__unix__=1 -D__unix=1 \
    -fsyntax-only -Werror -x c "$work/probe.c"
echo "opensmtpd fparseln probe: ok"
