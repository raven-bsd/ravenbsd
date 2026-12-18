#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Compile the portable CTF objects against the Raven userland sysroot.

set -eu
if [ "$#" -ne 3 ]; then
    echo "usage: $0 ARCH SYSROOT OUTPUT_ARCHIVE" >&2
    exit 2
fi

case "$1" in
    x86_64 | aarch64) target="$1-unknown-none" ;;
    *) echo "unsupported architecture: $1" >&2; exit 2 ;;
esac
sysroot=$2
output=$3
if [ ! -f "$sysroot/usr/include/sys/types.h" ]; then
    echo "Raven libc headers are missing from $sysroot" >&2
    exit 1
fi

here=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
compat=$here/compat/userland
donor=$here/freebsd
common=$donor/cddl/contrib/opensolaris/common/ctf
libctf=$donor/cddl/contrib/opensolaris/lib/libctf/common
directory=$(dirname "$output")
mkdir -p "$directory"
tmp=$(mktemp -d "$directory/.ctf-common.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT

for source in "$common"/ctf_*.c "$libctf/ctf_subr.c"; do
    object=$(basename "$source" .c).o
    "${CC:-clang}" --target="$target" --sysroot="$sysroot" -std=c11 -O2 -fPIC \
        -D_DEFAULT_SOURCE -DCTF_OLD_VERSIONS -Werror=implicit-function-declaration \
        -Werror=incompatible-pointer-types -Wno-pointer-sign \
        -isystem "$sysroot/usr/include" -I"$compat" -include "$compat/solaris_types.h" \
        -I"$donor/sys/cddl/contrib/opensolaris/uts/common" -I"$donor/sys" -I"$common" \
        -c "$source" -o "$tmp/$object"
done

"${AR:-llvm-ar}" rcs "$tmp/ctf-common.a" "$tmp"/*.o
mv "$tmp/ctf-common.a" "$output"
