#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S943 posix-options fixture and pack build/fixtures/posix-options/initfs.img.
# The fixture is `/init`, like the S938 timer-registry case: no service set is needed because the
# option rows only use namespace-free interfaces (threads, locks, timers, clocks, mmap). The
# file-backed rows (fsync/fadvise, shm, posix_spawn) are covered by the platform host tests, and
# the minimal initfs has no ramfs mount to exercise them.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-ravenbsd
        linker_script=$root/tests/libc/target/x86_64.ld
        fp_flags="-mno-sse -mno-mmx -msoft-float"
        linker_flavor=
        ;;
    aarch64)
        target=aarch64-unknown-ravenbsd
        linker_script=$root/userland/linker/aarch64.ld
        fp_flags=-mgeneral-regs-only
        linker_flavor="-Wl,-m,aarch64linux"
        ;;
    *)
        echo "posix-options fixture: unsupported architecture $arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/posix-options
mkdir -p "$out"

sysroot=${RAVENLIBC_SYSROOT:-$root/build/$arch/sysroot}
if [ -z "${RAVENLIBC_SYSROOT:-}" ]; then
    libc_archive=$sysroot/usr/lib/libc.a
    stale=0
    if [ ! -f "$libc_archive" ]; then
        stale=1
    elif [ -n "$(find libc/ravenlibc/crates libc/ravenlibc/abi libc/ravenlibc/crt \
        libc/ravenlibc/include libc/ravenlibc/Cargo.toml -newer "$libc_archive" -print -quit 2>/dev/null)" ]; then
        stale=1
    fi
    if [ "$stale" -eq 1 ]; then
        cargo xtask libc-pack --arch "$arch" || exit 1
    fi
fi
for file in \
    "$sysroot/usr/lib/crt1.o" \
    "$sysroot/usr/lib/crti.o" \
    "$sysroot/usr/lib/crtn.o" \
    "$sysroot/usr/lib/libc.a"; do
    if [ ! -e "$file" ]; then
        echo "posix-options fixture: missing $file (run cargo xtask libc-pack --arch $arch)" >&2
        exit 1
    fi
done

CC=${CC:-clang}
if ! command -v "$CC" >/dev/null 2>&1; then
    echo "posix-options fixture: $CC not found" >&2
    exit 1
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
    echo "posix-options fixture: ld.lld not found" >&2
    exit 1
fi

"$CC" --target="$target" --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 $fp_flags \
    -I "$root/libc/ravenlibc/tests/c" \
    -c tests/fixtures/posix-options/posix-options.c -o "$out/posix-options.o"

builtins=
if [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins=1
fi

if [ -n "$builtins" ]; then
    "$CC" --target="$target" --sysroot="$sysroot" -fuse-ld=lld $linker_flavor \
        -nostdlib -nostartfiles -static -T"$linker_script" \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
        "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/posix-options.o" \
        -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
        "$sysroot/usr/lib/crtn.o" -o "$out/posix-options"
else
    "$CC" --target="$target" --sysroot="$sysroot" -fuse-ld=lld $linker_flavor \
        -nostdlib -nostartfiles -static -T"$linker_script" \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
        "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/posix-options.o" \
        -L"$sysroot/usr/lib" -lc \
        "$sysroot/usr/lib/crtn.o" -o "$out/posix-options"
fi

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$out/posix-options:0755"

echo "posix-options: $out/initfs.img"
