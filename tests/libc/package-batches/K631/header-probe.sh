#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K631 header probe: compile the libev Solaris port surface against the
# ravenlibc include tree. Exit 0 only when the opt-in ETIME, EBADFD and
# uint_t resolve.

set -u

probe_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$probe_dir/../../../.." && pwd)

: "${CC:=clang}"
if ! command -v "$CC" >/dev/null 2>&1; then
	printf 'K631 header probe: %s not found\n' "$CC" >&2
	exit 77
fi

arch=${K631_ARCH:-x86_64}

exec "$CC" -std=gnu17 -Wall -Wextra -Werror -fsyntax-only \
	-I "$root/libc/ravenlibc/include" \
	-I "$root/libc/ravenlibc/abi/generated/include" \
	-I "$root/libc/ravenlibc/arch/$arch/include" \
	"$probe_dir/header_probe.c"
