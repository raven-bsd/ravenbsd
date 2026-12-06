#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S875: assert the aarch64 TLS pair is the shared add-on product with the
# upstream SONAMEs and no unresolved soft-float compiler builtins. The
# regression is the aarch64 `-mgeneral-regs-only` flag, which makes clang
# emit `__adddf3`, `__floatdidf` and friends that aarch64 libgcc does not
# provide; the shared link then leaves them undefined.
#
# Usage: sh tests/release/aarch64-tls/check.sh [libdir]

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
libdir=${1:-$root/build/tls/aarch64/lib}

die() {
    echo "aarch64-tls: $*" >&2
    exit 1
}

# The soft-float helper families the compiler emits with -mgeneral-regs-only.
softfloat_re='^__(add|sub|mul|div|neg|cmp)(df|sf)3?$|^__(eq|ne|lt|le|gt|ge|unord|ord)(df|sf)2$|^__(fix|float)(un)?(df|sf|di|si)$|^__extendsfdf2$|^__truncdfsf2$'

check_pair() {
    name=$1
    need1=$2
    need2=$3
    so=$libdir/lib$name.so.3
    [ -f "$so" ] || die "missing $so"
    readelf -d "$so" | grep -Fq "Library soname: [lib$name.so.3]" ||
        die "lib$name.so.3 has no upstream SONAME"
    readelf -d "$so" | grep -Fq "Shared library: [$need1]" ||
        die "lib$name.so.3 does not need $need1"
    if [ -n "$need2" ]; then
        readelf -d "$so" | grep -Fq "Shared library: [$need2]" ||
            die "lib$name.so.3 does not need $need2"
    fi
    unresolved=$(readelf -Ws "$so" | awk '$7 == "UND" { print $8 }' | grep -E "$softfloat_re" || true)
    [ -z "$unresolved" ] ||
        die "lib$name.so.3 has unresolved soft-float builtins: $unresolved"
    echo "aarch64-tls: lib$name.so.3 ok"
}

check_pair crypto libc.so.1 ""
check_pair ssl libcrypto.so.3 libc.so.1
