#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S85k: stage the release profile's /usr/libexec/pty-path for the image target.
#
# profiles/release-test.d/89-ssh-tty.toml stages build/fixtures/pty-path/pty-path
# without an {arch} placeholder, and tests/fixtures/pty-path/build.sh builds
# x86_64 only. The initfs builder rejects that binary for aarch64 as a foreign
# ELF, so this gate prerequisite compiles the same K570 fixture source with the
# target sysroot. No fixture or profile source is changed.
#
# Usage: sh stage-pty-path.sh <x86_64|aarch64> <product-root>

set -eu

arch=${1:?usage: stage-pty-path.sh <arch> <root>}
root=${2:?usage: stage-pty-path.sh <arch> <root>}

if [ "$arch" = x86_64 ]; then
    exec sh "$root/tests/fixtures/pty-path/build.sh"
fi
if [ "$arch" != aarch64 ]; then
    echo "stage-pty-path: unsupported arch $arch" >&2
    exit 2
fi

sysroot=$root/build/aarch64/sysroot
if [ ! -f "$sysroot/usr/lib/libc.a" ] || [ ! -f "$sysroot/usr/lib/crt1.o" ]; then
    (cd "$root" && cargo xtask libc-pack --arch aarch64)
fi

out=$root/build/fixtures/pty-path
mkdir -p "$out"
CC=${CC:-clang}
command -v "$CC" >/dev/null 2>&1 || {
    echo "stage-pty-path: $CC not found" >&2
    exit 77
}
if ! command -v ld.lld >/dev/null 2>&1; then
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')
    if [ -n "$host" ]; then
        lld_dir=$(rustc --print sysroot 2>/dev/null)/lib/rustlib/$host/bin/gcc-ld
        if [ -x "$lld_dir/ld.lld" ]; then
            PATH="$lld_dir:$PATH"
            export PATH
        fi
    fi
fi
builtins=/usr/lib/gcc-cross/aarch64-linux-gnu/11/libgcc.a
[ -f "$builtins" ] || {
    echo "stage-pty-path: missing aarch64 builtins $builtins" >&2
    exit 1
}

"$CC" --target=aarch64-unknown-ravenbsd --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 -mgeneral-regs-only \
    -c "$root/tests/fixtures/pty-path/pty-path.c" -o "$out/pty-path-aarch64.o"

"$CC" --target=aarch64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
    -Wl,-m,aarch64linux -nostdlib -nostartfiles -static \
    -T"$root/userland/linker/aarch64.ld" \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/pty-path-aarch64.o" \
    -L"$sysroot/usr/lib" -lc "$builtins" "$sysroot/usr/lib/crtn.o" \
    -o "$out/pty-path"

echo "stage-pty-path: staged $out/pty-path for aarch64"
