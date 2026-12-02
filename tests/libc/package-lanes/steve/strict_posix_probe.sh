#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Probe for a strict-ISO package that still uses POSIX interfaces: with
# -std=c99 the BSD headers must keep the POSIX declarations visible, as
# FreeBSD does. freetype's ftsystem.c compiles with -std=c99 and calls
# open/fcntl/mmap/munmap.
#
# Usage: sh tests/libc/package-lanes/steve/strict_posix_probe.sh

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cat >"$work/probe.c" <<'EOF'
#include <fcntl.h>
#include <sys/mman.h>

int main(void)
{
	int fd = open("/dev/null", O_RDONLY);
	fcntl(fd, F_GETFD);
	void *map = mmap(0, 4096, PROT_READ, MAP_PRIVATE, fd, 0);
	munmap(map, 4096);
	return 0;
}
EOF

clang --target=x86_64-unknown-ravenbsd \
    -nostdinc \
    -isystem "$(clang -print-resource-dir)/include" \
    -isystem "$root/libc/ravenlibc/arch/x86_64/include" \
    -isystem "$root/libc/ravenlibc/include" \
    -D__ravenbsd__=1 -D__unix__=1 -D__unix=1 \
    -std=c99 -pedantic -Wall -Werror -Werror=implicit-function-declaration \
    -fsyntax-only -x c "$work/probe.c"
echo "strict posix probe: ok"
