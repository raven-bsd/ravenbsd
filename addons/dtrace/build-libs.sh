#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the FreeBSD ELF, CTF, and output libraries against the Raven userland sysroot.

set -eu
if [ "$#" -ne 4 ]; then
    echo "usage: $0 ARCH SYSROOT ZLIB_PREFIX OUTPUT_DIR" >&2
    exit 2
fi

case "$1" in
    x86_64 | aarch64) target="$1-unknown-none" ;;
    *) echo "unsupported architecture: $1" >&2; exit 2 ;;
esac
sysroot=$2
zlib=$3
output=$4
if [ ! -f "$sysroot/usr/include/sys/types.h" ]; then
    echo "Raven libc headers are missing from $sysroot" >&2
    exit 1
fi
if [ ! -f "$zlib/include/zlib.h" ] || [ ! -f "$zlib/lib/libz.a" ]; then
    echo "Raven zlib headers or archive are missing from $zlib" >&2
    exit 1
fi

here=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
compat=$here/compat/userland
donor=$here/freebsd
common=$donor/cddl/contrib/opensolaris/common/ctf
libctf=$donor/cddl/contrib/opensolaris/lib/libctf/common
elf=$donor/contrib/elftoolchain/libelf
xo=$donor/contrib/libxo/libxo
mkdir -p "$output"
tmp=$(mktemp -d "$output/.dtrace-libs.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT

compile() {
    source=$1
    object=$2
    shift 2
    "${CC:-clang}" --target="$target" --sysroot="$sysroot" -std=c11 -O2 -fPIC \
        -D_DEFAULT_SOURCE -Werror=implicit-function-declaration \
        -Werror=incompatible-pointer-types -Wno-pointer-sign \
        -isystem "$sysroot/usr/include" -I"$compat" -I"$here/compat/common" \
        -include string.h -include solaris_types.h \
        -I"$donor/sys" -I"$donor/include" -I"$elf" \
        "$@" -c "$source" -o "$object"
}

mkdir "$tmp/elf" "$tmp/ctf" "$tmp/xo"
for generator in libelf_convert libelf_fsize libelf_msize; do
    "${M4:-m4}" -D "SRCDIR=$elf" "$elf/$generator.m4" > "$tmp/$generator.c"
done
for source in "$elf"/*.c "$tmp"/libelf_*.c; do
    compile "$source" "$tmp/elf/$(basename "$source" .c).o" \
        -I"$donor/contrib/elftoolchain/common" -include "$compat/elftoolchain.h"
done
for source in "$common"/ctf_*.c "$libctf"/ctf_*.c; do
    compile "$source" "$tmp/ctf/$(basename "$source" .c).o" \
        -DCTF_OLD_VERSIONS -I"$zlib/include" -I"$common" \
        -I"$donor/sys/cddl/contrib/opensolaris/uts/common"
done
for source in "$xo"/*.c; do
    compile "$source" "$tmp/xo/$(basename "$source" .c).o" -D_XOPEN_SOURCE=700
done

"${AR:-llvm-ar}" rcs "$tmp/libelf.a" "$tmp/elf"/*.o
"${AR:-llvm-ar}" rcs "$tmp/libctf.a" "$tmp/ctf"/*.o
"${AR:-llvm-ar}" rcs "$tmp/libxo.a" "$tmp/xo"/*.o
mv "$tmp/libelf.a" "$tmp/libctf.a" "$tmp/libxo.a" "$output/"
