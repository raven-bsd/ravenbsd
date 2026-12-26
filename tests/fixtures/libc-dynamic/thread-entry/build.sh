#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the K600-139 thread-entry fixture as the libc-test profile's /usr/libexec/libc-test.
# The worker is a naked probe that records rsp & 15 at the user start function's first
# instruction, so the test states the SysV x86-64 entry rule directly.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-${1:-x86_64}}
case $arch in
    x86_64) ;;
    *)
        printf 'libc-thread-entry: x86_64 only (the #GP is the x86-64 stack rule)\n' >&2
        exit 77
        ;;
esac

# Refresh the sysroot, the shared libc and the libc-test profile files.
sh tests/libc/target/build.sh dynamic "$arch" >/dev/null

sysroot=${RAVENLIBC_SYSROOT:-$root/build/$arch/sysroot}
CC=${CC:-clang}
command -v "$CC" >/dev/null 2>&1 || {
    printf 'libc-thread-entry: %s not found\n' "$CC" >&2
    exit 77
}

out=build/fixtures/libc-dynamic-thread-entry
mkdir -p "$out"

"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -fPIE -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 \
    -I "$root/libc/ravenlibc/tests/c" -c \
    tests/fixtures/libc-dynamic/thread-entry/thread-entry.c -o "$out/thread-entry.o"

builtins=
if [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins=1
fi

if [ -n "$builtins" ]; then
    "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
        -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
        -Wl,--image-base=0x400000 -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
        -Wl,--error-limit=0 \
        "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$out/thread-entry.o" \
        -L"$sysroot/lib" -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
        "$sysroot/usr/lib/crtn.o" -o "$out/libc-test"
else
    "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
        -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
        -Wl,--image-base=0x400000 -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
        -Wl,--error-limit=0 \
        "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$out/thread-entry.o" \
        -L"$sysroot/lib" -L"$sysroot/usr/lib" -lc \
        "$sysroot/usr/lib/crtn.o" -o "$out/libc-test"
fi

cp "$out/libc-test" build/libc-test/libc-test
