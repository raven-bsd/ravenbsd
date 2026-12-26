#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the K600-139 env-library-path fixture:
#   /usr/lib/libplug.so  DT_NEEDED libc-child, no RPATH/RUNPATH
#   /usr/libexec/libc-child  the second-level object (chain_value)
#   /usr/libexec/libc-test   the program; it re-executes itself with LD_LIBRARY_PATH=/bin and then
#                    dlopens /usr/lib/libplug.so, so the env path is the only way to resolve the
#                    middle object's own dependency.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-${1:-x86_64}}
case $arch in
    x86_64) ;;
    *)
        printf 'libc-env-library-path: x86_64 only in this ticket\n' >&2
        exit 77
        ;;
esac

sh tests/libc/target/build.sh dynamic "$arch" >/dev/null

sysroot=${RAVENLIBC_SYSROOT:-$root/build/$arch/sysroot}
CC=${CC:-clang}
command -v "$CC" >/dev/null 2>&1 || {
    printf 'libc-env-library-path: %s not found\n' "$CC" >&2
    exit 77
}

out=build/fixtures/libc-dynamic-env-library-path
mkdir -p "$out"

compile_pic() {
    "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
        -std=gnu11 -O1 -g0 -msse2 -fPIC -Wall -Wextra -Werror=implicit-function-declaration \
        -D__ravenbsd__=1 -D__unix__=1 \
        -I "$root/libc/ravenlibc/tests/c" -c "$1" -o "$2"
}

compile_pie() {
    "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
        -std=gnu11 -O1 -g0 -msse2 -fPIE -Wall -Wextra -Werror=implicit-function-declaration \
        -D__ravenbsd__=1 -D__unix__=1 \
        -I "$root/libc/ravenlibc/tests/c" -c "$1" -o "$2"
}

compile_pic tests/fixtures/libc-dynamic/env-library-path/chain.c "$out/chain.o"
compile_pic tests/fixtures/libc-dynamic/env-library-path/mid.c "$out/mid.o"
compile_pie tests/fixtures/libc-dynamic/env-library-path/main.c "$out/main.o"

builtins=
if [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins=1
fi

"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
    -shared -nostdlib -nostartfiles -Wl,-soname,libc-child \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
    "$out/chain.o" -o "$out/libc-child"

"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
    -shared -nostdlib -nostartfiles -Wl,-soname,libplug.so \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
    "$out/mid.o" "$out/libc-child" -o "$out/libplug.so"

if [ -n "$builtins" ]; then
    "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
        -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
        -Wl,--image-base=0x400000 -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
        -Wl,--error-limit=0 \
        "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$out/main.o" \
        -L"$sysroot/lib" -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
        "$sysroot/usr/lib/crtn.o" -o "$out/libc-test"
else
    "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
        -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
        -Wl,--image-base=0x400000 -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
        -Wl,--error-limit=0 \
        "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$out/main.o" \
        -L"$sysroot/lib" -L"$sysroot/usr/lib" -lc \
        "$sysroot/usr/lib/crtn.o" -o "$out/libc-test"
fi

if ! llvm-readelf -d "$out/libplug.so" | grep -q 'NEEDED.*libc-child'; then
    printf 'libc-env-library-path: middle object does not need libc-child\n' >&2
    exit 1
fi
if llvm-readelf -d "$out/libplug.so" | grep -Eq 'RPATH|RUNPATH'; then
    printf 'libc-env-library-path: middle object must not carry a search path\n' >&2
    exit 1
fi

cp "$out/libc-test" build/libc-test/libc-test
cp "$out/libplug.so" build/libc-test/libplug.so
cp "$out/libc-child" build/libc-test/libc-child
