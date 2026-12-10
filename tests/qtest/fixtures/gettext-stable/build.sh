#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S1017 gettext lifetime C case and pack it as the image's /init together with the
# installed en_US.UTF-8 LC_MESSAGES data that setlocale validates.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        linker_script=$root/tests/libc/target/x86_64.ld
        fp_flags="-mno-sse -mno-mmx -msoft-float"
        linker_flavor=
        ;;
    aarch64)
        linker_script=$root/userland/linker/aarch64.ld
        fp_flags=-mgeneral-regs-only
        linker_flavor="-Wl,-m,aarch64linux"
        ;;
    *)
        echo "gettext-stable fixture: unsupported architecture $arch" >&2
        exit 2
        ;;
esac

sysroot=$root/build/$arch/sysroot
libc_archive=$sysroot/usr/lib/libc.a
if [ ! -f "$libc_archive" ] ||
    [ -n "$(find "$root/libc/ravenlibc/crates" "$root/libc/ravenlibc/abi" \
        -newer "$libc_archive" -print -quit 2>/dev/null)" ]; then
    cargo xtask libc-pack --arch "$arch"
fi

out=$root/build/fixtures/gettext-stable
source_file=$root/tests/qtest/fixtures/gettext-stable/gettext-stable.c
object=$out/obj/gettext-stable.o
binary=$out/gettext-stable

mkdir -p "$out/obj"

CC=${CC:-clang}
"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 $fp_flags \
    -I "$root/libc/ravenlibc/tests/c" -c "$source_file" -o "$object"

builtins=
if [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins="-lclang_rt.builtins"
fi

"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld $linker_flavor \
    -nostdlib -nostartfiles -static -T"$linker_script" \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
    "$sysroot/usr/lib/crtbegin.o" "$object" \
    -L"$sysroot/usr/lib" -lc $builtins \
    "$sysroot/usr/lib/crtend.o" "$sysroot/usr/lib/crtn.o" -o "$binary"

sh tests/libc/target/shape-check.sh "$binary"

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$binary"

printf 'gettext-stable: built %s\n' "$out/initfs.img"
