#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Link probe for the BSD getdomainname export: sudo calls the symbol, and the
# declaration alone is not enough, so this compiles and links a target program
# against the fresh sysroot libc.a with the same static link recipe libc-world
# uses for package programs.
#
# Usage: sh tests/libc/package-lanes/steve/getdomainname_probe.sh

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cd "$root"
cargo xtask libc-pack --arch x86_64 >/dev/null
sysroot=build/x86_64/sysroot

cat >"$work/probe.c" <<'EOF'
#include <unistd.h>

int main(void)
{
	char domain[256];

	return getdomainname(domain, sizeof(domain));
}
EOF

clang --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
    -D__ravenbsd__=1 -D__unix__=1 -D__unix=1 \
    -fuse-ld=lld -nostdlib -nostartfiles -static \
    -Wl,--error-limit=0 -Wl,-z,max-page-size=4096 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
    "$work/probe.c" -x none \
    -L"$sysroot/lib" -L"$sysroot/usr/lib" -lc \
    "$sysroot/usr/lib/crtn.o" -o "$work/probe"
echo "getdomainname probe: ok"
