#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S952 spawn tty-inheritance probe into build/libc-test/. The libc-test profile
# stages these two binaries and runs the parent as a one-shot service whose standard
# descriptors are the console tty, so the spawned child inherits three tty descriptors.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

sh tests/libc/target/build.sh spawn x86_64
RAVEN_QT_ARCH=x86_64 sh tests/fixtures/exec-canary/build.sh

sysroot=${RAVENLIBC_SYSROOT:-$root/build/x86_64/sysroot}
out=$root/build/libc-test
linker=$root/tests/libc/target/x86_64.ld
CC=${CC:-clang}

if ! command -v ld.lld >/dev/null 2>&1; then
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p' || true)
    if [ -n "$host" ]; then
        lld_dir=$(rustc --print sysroot 2>/dev/null)/usr/lib/rustlib/$host/bin/gcc-ld
        if [ -x "$lld_dir/ld.lld" ]; then
            PATH="$lld_dir:$PATH"
            export PATH
        fi
    fi
fi

case $sysroot in
    /*) ;;
    *) sysroot=$root/$sysroot ;;
esac

if [ ! -f "$sysroot/usr/lib/libc.a" ]; then
    printf 'spawn-tty-inherit: missing %s/usr/lib/libc.a\n' "$sysroot" >&2
    exit 1
fi

builtins=
if [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins=1
fi

mkdir -p "$out/obj"

compile() {
    "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
        -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
        -D__ravenbsd__=1 -D__unix__=1 -mno-sse -mno-mmx -msoft-float \
        -I "$root/libc/ravenlibc/tests/c" \
        -c "$root/tests/qtest/fixtures/spawn-tty-inherit/$1" -o "$out/obj/$2"
}

link() {
    if [ -n "$builtins" ]; then
        "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
            -nostdlib -nostartfiles -static -T"$linker" \
            -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
            "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/obj/$1" \
            -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
            "$sysroot/usr/lib/crtn.o" -o "$out/$2"
    else
        "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
            -nostdlib -nostartfiles -static -T"$linker" \
            -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
            "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/obj/$1" \
            -L"$sysroot/usr/lib" -lc \
            "$sysroot/usr/lib/crtn.o" -o "$out/$2"
    fi
}

compile spawn_tty_inherit.c spawn_tty_inherit.o
compile spawn_tty_inherit_child.c spawn_tty_inherit_child.o
link spawn_tty_inherit.o libc-test
link spawn_tty_inherit_child.o libc-child
