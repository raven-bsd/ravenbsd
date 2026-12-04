#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Static-link probe for the compiler runtime: a target program that names a
# compiler-rt builtin symbol must link with the same runtime support the
# generated wrapper adds. redis reaches the same symbol through its
# __builtin_cpu_supports helpers.
#
# Usage: sh tests/libc/package-lanes/steve/unwind_probe.sh

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cd "$root"
cargo xtask libc-pack --arch x86_64 >/dev/null
sysroot=build/x86_64/sysroot
arch=x86_64

cat >"$work/probe.c" <<'EOF'
extern int __cpu_model;

int main(void)
{
	return __cpu_model;
}
EOF

resource=$(clang -print-resource-dir)
builtins=$resource/lib/linux/libclang_rt.builtins-$arch.a

clang --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
    -D__ravenbsd__=1 -D__unix__=1 -D__unix=1 \
    -fuse-ld=lld -nostdlib -nostartfiles -static \
    -Wl,--error-limit=0 -Wl,-z,max-page-size=4096 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
    "$work/probe.c" -x none \
    -L"$sysroot/lib" -L"$sysroot/usr/lib" -lc \
    "$builtins" "$sysroot/usr/lib/crtn.o" -o "$work/probe"
echo "unwind probe: ok"
