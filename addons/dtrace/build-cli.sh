#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

set -eu
if [ "$#" -ne 4 ]; then
    echo "usage: $0 ARCH SYSROOT ZLIB_PREFIX OUTPUT_DIR" >&2
    exit 2
fi

arch=$1
sysroot=$2
zlib=$3
out=$4
case "$arch" in
    aarch64|x86_64) ;;
    *) exit 2 ;;
esac
here=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
compat=$here/compat/userland
donor=$here/freebsd

sh "$here/build-dtrace-objects.sh" "$arch" "$sysroot" "$out"
sh "$here/build-libs.sh" "$arch" "$sysroot" "$zlib" "$out"

"${CC:-clang}" --target="$arch-unknown-none" --sysroot="$sysroot" \
    -D_DEFAULT_SOURCE -O2 -isystem "$sysroot/usr/include" -I"$compat" \
    -I"$donor/lib/libproc" -I"$donor/lib/librtld_db" -I"$donor/contrib/elftoolchain/libelf" \
    -I"$donor/sys" \
    -I"$here/compat/common" -include solaris_types.h \
    -c "$compat/engine_platform.c" -o "$out/engine_platform.o"
lib=$sysroot/usr/lib
if [ "${DTRACE_DYNAMIC:-0}" = 1 ]; then
    mode=-pie
    crt=$lib/Scrt1.o
    set -- -Wl,--dynamic-linker=/usr/libexec/ld-elf.so.1 "${DTRACE_LIBC_SO:-$lib/libc.so.1}"
else
    mode=-static
    crt=$lib/crt1.o
    set --
fi
if [ "$arch" = aarch64 ]; then
    builtins=$(sh "$here/aarch64-builtins.sh")
    set -- "$@" "$builtins"
fi
"${CC:-clang}" --target="$arch-unknown-linux-gnu" -fuse-ld=lld -nostdlib \
    "$mode" -Wl,-z,max-page-size=4096 "$crt" "$lib/crti.o" \
    "$out/dtrace.o" "$out/engine_platform.o" "$out/dtrace-frontend.a" \
    "$out/libctf.a" "$out/libelf.a" "$out/libxo.a" "$zlib/lib/libz.a" \
    "$@" "$lib/libc.a" "$lib/crtn.o" -o "$out/dtrace"
