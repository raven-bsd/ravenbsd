#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the K600-PTHREAD-TIMER-WAKE C probe against the generated ravenlibc
# sysroot and pack build/fixtures/event-timer-wake/initfs.img. The probe is the
# exact libc path Ruby uses: eventfd + epoll_ctl(EPOLLIN) + a worker thread in
# epoll_wait, signalled from the main thread.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
if [ "$arch" != x86_64 ]; then
    printf 'skipped: event-timer-wake is x86_64 only\n'
    exit 77
fi

out=$root/build/fixtures/event-timer-wake
mkdir -p "$out"
sysroot=$root/build/$arch/sysroot

if [ ! -f "$sysroot/usr/lib/libc.a" ] || [ ! -f "$sysroot/usr/lib/crt1.o" ] ||
    [ -n "$(find "$root/libc/ravenlibc/crates" "$root/libc/ravenlibc/abi" \
        "$root/libc/ravenlibc/crt" "$root/libc/ravenlibc/Cargo.toml" \
        -newer "$sysroot/usr/lib/libc.a" -print -quit 2>/dev/null)" ]; then
    cargo xtask libc-pack --arch "$arch"
fi

CC=${CC:-clang}
if ! command -v "$CC" >/dev/null 2>&1; then
    printf 'skipped: %s not found\n' "$CC"
    exit 77
fi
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
if ! command -v ld.lld >/dev/null 2>&1; then
    printf 'skipped: ld.lld not found\n'
    exit 77
fi

obj=$out/probe.o
"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 -mno-sse -mno-mmx -msoft-float \
    -c "$root/tests/fixtures/event-timer-wake/probe.c" -o "$obj"

builtins=
if [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins="-lclang_rt.builtins"
fi

"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld \
    -nostdlib -nostartfiles -static -T"$root/tests/libc/target/x86_64.ld" \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
    "$sysroot/usr/lib/crtbegin.o" "$obj" \
    -L"$sysroot/usr/lib" -lc $builtins \
    "$sysroot/usr/lib/crtend.o" "$sysroot/usr/lib/crtn.o" -o "$out/event-timer-wake"

cargo xtask initfs --arch "$arch" --profile server
cargo build -p raven-b70-overlay

cp "$root/build/$arch/initfs.img" "$out/base.img"
"$root/target/debug/raven-b70-overlay" \
    "$out/base.img" \
    "$out/initfs.img" \
    "/usr/libexec/event-probe=$out/event-timer-wake:0755" \
    "/etc/services.d/event-probe.toml=$root/tests/fixtures/event-timer-wake/event-probe.toml" \
    "/etc/svcd.conf=$root/tests/fixtures/event-timer-wake/svcd.conf"

printf 'event-timer-wake: fixture built\n'
