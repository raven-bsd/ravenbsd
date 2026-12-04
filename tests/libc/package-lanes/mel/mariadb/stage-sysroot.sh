#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Stage the mariadb build and run prerequisites from a built package-world
# output tree into the target sysroot:
#
#   zlib openssl ncurses libedit pcre2 libunwind libcxxrt libcxx
#
# The Debian dfsg mariadb source drops its bundled copies, so the cross build
# resolves them through the sysroot. The dependencies are built once with
# libc-world into OUT (one named package per invocation) and are inputs here,
# never part of the mariadb result.
#
# Usage: sh stage-sysroot.sh OUT
#        OUT is a libc-world --out directory with those packages built.

set -eu

if [ "$#" -ne 1 ]; then
    echo "usage: $0 OUT" >&2
    exit 2
fi

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../.." && pwd -P)
out=$1
sysroot=${K600_SYSROOT:-$root/build/x86_64/sysroot}

if [ ! -d "$sysroot/usr/lib" ]; then
    echo "stage-sysroot: missing sysroot $sysroot; run cargo xtask libc-pack first" >&2
    exit 2
fi

# libcxxrt carries cxxabi.h; libcxx carries the rest of include/c++ and must
# merge after it. libunwind installs no public header.
for package in zlib openssl ncurses libedit pcre2 libunwind libcxxrt libcxx; do
    stage=$out/x86_64/$package/dest/usr
    if [ ! -d "$stage" ]; then
        echo "stage-sysroot: missing $stage; build $package into $out first" >&2
        exit 2
    fi
    cp -a "$stage/." "$sysroot/usr/"
done

for header in zlib.h openssl/ssl.h ncurses.h editline/readline.h pcre2.h c++/v1/iostream; do
    test -f "$sysroot/usr/include/$header" || {
        echo "stage-sysroot: missing sysroot header $header" >&2
        exit 1
    }
done
for library in libz.a libssl.a libcrypto.a libncurses.a libedit.a libpcre2-8.a \
    libunwind.a libcxxrt.a libc++.a; do
    test -f "$sysroot/usr/lib/$library" || {
        echo "stage-sysroot: missing sysroot library $library" >&2
        exit 1
    }
done

echo "stage-sysroot: mariadb prerequisites staged in $sysroot"
