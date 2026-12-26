#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S942 vectored-I/O fixture into the libc-test profile driver slot. The profile runs
# /usr/libexec/libc-test as its one-shot client; the initfsd/vfsd/ramfsd services provide file: and the
# /tmp ramfs the fixture writes to.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
if [ "$arch" != x86_64 ]; then
    echo "vectored-io fixture: x86_64 only" >&2
    exit 77
fi

sysroot=${RAVENLIBC_SYSROOT:-$root/build/$arch/sysroot}
. "$root/tests/fixtures/libc-sysroot.sh"
ensure_libc_sysroot "$root" "$arch" "$sysroot" vectored-io

# Stage the profile's loader, libc, helper and plugin files. This also builds a libc-test
# driver; the vectored-io program replaces it below.
sh tests/libc/target/build.sh dynamic "$arch"

CC=${CC:-clang}
command -v "$CC" >/dev/null 2>&1 || {
    echo "vectored-io fixture: $CC not found" >&2
    exit 77
}
if ! command -v ld.lld >/dev/null 2>&1; then
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')
    if [ -n "$host" ]; then
        lld_dir=$(rustc --print sysroot 2>/dev/null)/usr/lib/rustlib/$host/bin/gcc-ld
        if [ -x "$lld_dir/ld.lld" ]; then
            PATH="$lld_dir:$PATH"
            export PATH
        fi
    fi
fi
if ! command -v ld.lld >/dev/null 2>&1; then
    echo "vectored-io fixture: ld.lld not found" >&2
    exit 77
fi

out=build/fixtures/vectored-io
mkdir -p "$out" "$root/build/libc-test"
link_script=$root/tests/libc/target/x86_64.ld

"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 -mno-sse -mno-mmx -msoft-float \
    -c "$root/tests/fixtures/vectored-io/main.c" -o "$out/main.o"

"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld \
    -nostdlib -nostartfiles -static -T"$link_script" \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/main.o" \
    -L"$sysroot/usr/lib" -lc "$sysroot/usr/lib/crtn.o" \
    -o "$root/build/libc-test/libc-test"

echo "vectored-io fixture: staged build/libc-test/libc-test"
