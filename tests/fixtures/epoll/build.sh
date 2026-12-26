#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the K600-EPOLL-READY C probe and pack build/fixtures/epoll/initfs.img.
#
# The probe is a static C program linked against the generated ravenlibc
# sysroot, so the exact epoll_wait under test is the one the crate builds. The
# server profile supplies init, the file service and netd; the overlay switches
# netd to its loopback manifest (the profile's NIC manifest needs a virtio
# device), installs this probe as the test-only service and replaces the
# service configuration that exits QEMU with the probe status.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
if [ "$arch" != x86_64 ]; then
    printf 'skipped: epoll-ready is x86_64 only\n'
    exit 77
fi

out=$root/build/fixtures/epoll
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

obj=$out/epoll_ready.o
"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 -mno-sse -mno-mmx -msoft-float \
    -c "$root/tests/fixtures/epoll/epoll_ready.c" -o "$obj"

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
    "$sysroot/usr/lib/crtend.o" "$sysroot/usr/lib/crtn.o" -o "$out/epoll-ready"

cargo xtask initfs --arch "$arch" --profile server
cargo build -p raven-b70-overlay

cp "$root/build/$arch/initfs.img" "$out/base.img"
"$root/target/debug/raven-b70-overlay" \
    "$out/base.img" \
    "$out/initfs.img" \
    "/usr/libexec/netd-probe=$out/epoll-ready:0755" \
    "/etc/services.d/netd-probe.toml=$root/tests/fixtures/epoll/netd-probe.toml" \
    "/etc/services.d/netd.toml=$root/etc/services.d/netd.toml" \
    "/etc/svcd.conf=$root/tests/fixtures/epoll/svcd.conf"

printf 'epoll-ready: fixture built\n'
