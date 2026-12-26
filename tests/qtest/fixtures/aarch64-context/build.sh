#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S1007 AArch64 context-register probe and pack its one-shot initfs.
# The C caller and its assembly helpers use the native AArch64 C ABI (hard-float): the FP
# callee-saved registers d8-d15 are part of the public contract even though the packed libc
# artifact is built for the soft-float Rust target.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

out=build/qtest/fixtures/aarch64-context
mkdir -p "$out"
arch=${RAVEN_QT_ARCH:-aarch64}
if [ "$arch" != aarch64 ]; then
    echo "aarch64-context: only aarch64 is the S1007 acceptance target (got $arch)" >&2
    exit 1
fi

sysroot=$root/build/aarch64/sysroot
libc_archive=$sysroot/usr/lib/libc.a
if [ ! -f "$libc_archive" ] ||
    [ -n "$(find "$root/libc/ravenlibc/crates" "$root/libc/ravenlibc/abi" \
        "$root/libc/ravenlibc/include" "$root/libc/ravenlibc/crt" \
        "$root/libc/ravenlibc/Cargo.toml" "$root/xtask/src/libc_pack.rs" \
        -newer "$libc_archive" -print -quit 2>/dev/null)" ]; then
    cargo xtask libc-pack --arch aarch64
fi
for file in crt1.o crti.o crtn.o libc.a; do
    [ -f "$sysroot/usr/lib/$file" ] || {
        echo "aarch64-context: missing $sysroot/usr/lib/$file" >&2
        exit 1
    }
done

CC=${CC:-clang}
command -v "$CC" >/dev/null 2>&1 || {
    echo "aarch64-context: $CC not found" >&2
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
    echo "aarch64-context: ld.lld not found" >&2
    exit 77
fi

target=aarch64-unknown-ravenbsd
link_script=$root/userland/linker/aarch64.ld
builtins=
if [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins=1
fi

# Deliberately no -mgeneral-regs-only and no soft-float flag: this is the hard-float C caller
# the public exports must serve. -fno-builtin keeps setjmp/longjmp real public calls.
"$CC" --target="$target" --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -fno-builtin -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 \
    -c "$root/tests/qtest/fixtures/aarch64-context/main.c" -o "$out/main.o"
"$CC" --target="$target" --sysroot="$sysroot" \
    -c "$root/tests/qtest/fixtures/aarch64-context/helper.S" -o "$out/helper.o"

if [ -n "$builtins" ]; then
    "$CC" --target="$target" --sysroot="$sysroot" -fuse-ld=lld -Wl,-m,aarch64linux \
        -nostdlib -nostartfiles -static -T"$link_script" \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
        "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/main.o" "$out/helper.o" \
        -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
        "$sysroot/usr/lib/crtn.o" -o "$out/aarch64-context"
else
    "$CC" --target="$target" --sysroot="$sysroot" -fuse-ld=lld -Wl,-m,aarch64linux \
        -nostdlib -nostartfiles -static -T"$link_script" \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
        "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/main.o" "$out/helper.o" \
        -L"$sysroot/usr/lib" -lc \
        "$sysroot/usr/lib/crtn.o" -o "$out/aarch64-context"
fi

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$out/aarch64-context"

echo "aarch64-context: staged $out/initfs.img"
