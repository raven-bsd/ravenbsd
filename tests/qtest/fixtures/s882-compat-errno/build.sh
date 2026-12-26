#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S882 C-ABI errno row against the shipped headers and the static libc. The libc-test
# profile runs build/libc-test/libc-test as /usr/libexec/libc-test.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64) ;;
    aarch64) ;;
    *)
        echo "s882-compat-errno fixture: unsupported arch $arch" >&2
        exit 2
        ;;
esac

out=build/libc-test
sysroot=build/$arch/sysroot
mkdir -p "$out/obj"

# A stale sysroot would run the case against the previous libc; refresh it when any libc source
# is newer than the staged archive.
libc_archive=$sysroot/usr/lib/libc.a
stale=0
if [ ! -f "$libc_archive" ]; then
    stale=1
elif [ -n "$(find libc/ravenlibc/crates libc/ravenlibc/abi libc/ravenlibc/crt \
    libc/ravenlibc/Cargo.toml -newer "$libc_archive" -print -quit 2>/dev/null)" ]; then
    stale=1
fi
if [ "$stale" -eq 1 ]; then
    cargo xtask libc-pack --arch "$arch"
fi

case "$arch" in
    x86_64)
        target=x86_64-unknown-ravenbsd
        float="-mno-sse -mno-mmx -msoft-float"
        linker_script=tests/libc/target/x86_64.ld
        flavor=
        ;;
    aarch64)
        target=aarch64-unknown-ravenbsd
        float=-mgeneral-regs-only
        linker_script=userland/linker/aarch64.ld
        flavor="-Wl,-m,aarch64linux"
        ;;
esac

CC=${CC:-clang}
if ! command -v "$CC" >/dev/null 2>&1; then
    echo "s882-compat-errno fixture: $CC not found" >&2
    exit 77
fi

obj=$out/obj/s882-compat-errno.o
"$CC" --target="$target" --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 $float \
    -c tests/qtest/fixtures/s882-compat-errno/s882-compat-errno.c -o "$obj"

builtins=
if [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins=1
fi
if [ -n "$builtins" ]; then
    "$CC" --target="$target" --sysroot="$sysroot" -fuse-ld=lld $flavor \
        -nostdlib -nostartfiles -static -T"$linker_script" \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
        "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
        "$sysroot/usr/lib/crtbegin.o" "$obj" \
        -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
        "$sysroot/usr/lib/crtend.o" "$sysroot/usr/lib/crtn.o" -o "$out/libc-test"
else
    "$CC" --target="$target" --sysroot="$sysroot" -fuse-ld=lld $flavor \
        -nostdlib -nostartfiles -static -T"$linker_script" \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
        "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
        "$sysroot/usr/lib/crtbegin.o" "$obj" \
        -L"$sysroot/usr/lib" -lc \
        "$sysroot/usr/lib/crtend.o" "$sysroot/usr/lib/crtn.o" -o "$out/libc-test"
fi

# The libc-test profile stages these paths for every case; a static case has no child or plugin.
# The dynamic runtime must match the freshly built loader the image packs, so copy it from the
# `libc-link` output and refresh it when a libc source is newer.
dynamic_libc=build/$arch/libc.so.1
dynamic_stale=0
if [ ! -f "$dynamic_libc" ]; then
    dynamic_stale=1
elif [ -n "$(find libc/ravenlibc/crates libc/ravenlibc/abi libc/ravenlibc/crt \
    libc/ravenlibc/Cargo.toml -newer "$dynamic_libc" -print -quit 2>/dev/null)" ]; then
    dynamic_stale=1
fi
if [ "$dynamic_stale" -eq 1 ]; then
    cargo xtask libc-link --arch "$arch"
fi

: > "$out/libc-child"
: > "$out/libplug.so"
cp "build/$arch/libc.so.1" "$out/libc.so.1"
cp "build/$arch/ld-elf.so.1" "$out/ld-elf.so.1"
sh tests/libc/target/shape-check.sh "$out/libc-test"
