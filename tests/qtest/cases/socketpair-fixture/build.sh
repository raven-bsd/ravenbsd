#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the K206 libc socketpair fixture and pack build/fixtures/socketpair/<arch>/initfs.img.
# The fixture links the real libc.a; it does not call a raw kernel primitive directly.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-ravenbsd
        linker_script=$root/tests/libc/target/x86_64.ld
        fp_flags="-mno-sse -mno-mmx -msoft-float"
        linker_flavor=
        builtins_path=
        ;;
    aarch64)
        target=aarch64-unknown-ravenbsd
        linker_script=$root/userland/linker/aarch64.ld
        fp_flags=-mgeneral-regs-only
        linker_flavor=-Wl,-m,aarch64linux
        builtins_path=/usr/lib/gcc-cross/aarch64-linux-gnu/11/libgcc.a
        ;;
    *)
        echo "socketpair fixture: unsupported architecture $arch" >&2
        exit 1
        ;;
esac

out=build/fixtures/socketpair/$arch
mkdir -p "$out"

sysroot=$root/build/$arch/sysroot
# K441: refuse an artifact older than the sources before the mtime-based refresh can hide it.
if [ -f "$root/build/$arch/libc.stamp" ]; then
    cargo xtask libc-pack --arch "$arch" --verify || exit 1
fi
if [ -f "$root/build/$arch/libc-dso.stamp" ]; then
    cargo xtask libc-link --arch "$arch" --verify || exit 1
fi
libc_archive=$sysroot/usr/lib/libc.a
if [ ! -f "$libc_archive" ] ||
    [ -n "$(find "$root/libc/ravenlibc/crates" "$root/libc/ravenlibc/abi" \
        "$root/libc/ravenlibc/crt" "$root/libc/ravenlibc/Cargo.toml" \
        -newer "$libc_archive" -print -quit 2>/dev/null)" ]; then
    cargo xtask libc-pack --arch "$arch"
fi

for file in crt1.o crti.o crtn.o libc.a; do
    [ -f "$sysroot/usr/lib/$file" ] || {
        echo "socketpair fixture: missing $sysroot/usr/lib/$file" >&2
        exit 1
    }
done

CC=${CC:-clang}
command -v "$CC" >/dev/null 2>&1 || {
    echo "socketpair fixture: $CC not found" >&2
    exit 1
}
if ! command -v ld.lld >/dev/null 2>&1; then
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')
    lld_dir=$(rustc --print sysroot 2>/dev/null)/usr/lib/rustlib/$host/bin/gcc-ld
    if [ -x "$lld_dir/ld.lld" ]; then
        PATH="$lld_dir:$PATH"
        export PATH
    fi
fi

"$CC" --target="$target" --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 $fp_flags \
    -c "$root/tests/qtest/cases/socketpair-fixture/main.c" -o "$out/main.o"

builtins_arg=
if [ -n "$builtins_path" ]; then
    builtins_arg=$builtins_path
elif [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins_arg=-lclang_rt.builtins
fi

if [ -n "$builtins_arg" ]; then
    "$CC" --target="$target" --sysroot="$sysroot" -fuse-ld=lld $linker_flavor \
        -nostdlib -nostartfiles -static -T"$linker_script" \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
        "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/main.o" \
        -L"$sysroot/usr/lib" -lc "$builtins_arg" "$sysroot/usr/lib/crtn.o" \
        -o "$out/libc-socketpair"
else
    "$CC" --target="$target" --sysroot="$sysroot" -fuse-ld=lld $linker_flavor \
        -nostdlib -nostartfiles -static -T"$linker_script" \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
        "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/main.o" \
        -L"$sysroot/usr/lib" -lc "$sysroot/usr/lib/crtn.o" \
        -o "$out/libc-socketpair"
fi

init=$root/build/$arch/user/raven-init
if [ ! -x "$init" ]; then
    cargo xtask build user --arch "$arch" -p raven-init
fi

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$init" \
    "/usr/bin/libc-socketpair=$out/libc-socketpair" \
    "/etc/services.d/socketpair.toml=$root/tests/qtest/cases/socketpair.service.toml" \
    "/etc/svcd.conf=$root/tests/qtest/cases/socketpair.svcd.conf"

echo "socketpair fixture: $out/initfs.img"
