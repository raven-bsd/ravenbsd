#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S882 startup-hardening fixture and pack its initfs: a no_std /init that starts the
# initfs file server and spawns the dynamic PIE /child twenty times, the child itself (a C probe
# reporting its placement), and the loader and libc it needs.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        rustflags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C lto=no -C link-arg=-T$root/userland/linker/aarch64.ld"
        ;;
    *)
        echo "s882-startup-hardening fixture: unsupported arch $arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/s882-startup-hardening
fixture_dir=$root/build/qtest/s882-startup-hardening-target
mkdir -p "$out"

RUSTFLAGS="$rustflags" \
    CARGO_TARGET_DIR="$fixture_dir" \
    cargo build --manifest-path tests/qtest/fixtures/s882-startup-hardening/Cargo.toml \
    --target "$target" --release

init=$fixture_dir/$target/release/raven-s882-startup-hardening

# The dynamic loader, libc and the C child, built for the same architecture.
sh tests/libc/target/build.sh dynamic "$arch"

sysroot=${RAVENLIBC_SYSROOT:-$root/build/$arch/sysroot}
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

if [ "$arch" = aarch64 ]; then
    fp_flags=-mgeneral-regs-only
    linker_flavor="-Wl,-m,aarch64linux"
else
    fp_flags="-mno-sse -mno-mmx -msoft-float"
    linker_flavor=
fi

"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 $fp_flags -fPIE \
    -I "$root/libc/ravenlibc/tests/c" \
    -c tests/qtest/fixtures/s882-startup-hardening/s882-startup-hardening.c \
    -o "$out/child.o"

"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld $linker_flavor \
    -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
    -Wl,--image-base=0x400000 -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$out/child.o" \
    -L"$sysroot/lib" -L"$sysroot/usr/lib" -lc \
    "$sysroot/usr/lib/crtn.o" -o "$out/child"

readelf=${READELF:-}
if [ -z "$readelf" ]; then
    if command -v llvm-readelf >/dev/null 2>&1; then
        readelf=llvm-readelf
    else
        readelf=readelf
    fi
fi
if ! "$readelf" -h "$out/child" | grep -q 'Type:.*DYN'; then
    printf 's882: child is not ET_DYN\n' >&2
    exit 1
fi
if ! "$readelf" -l "$out/child" |
    grep -q 'Requesting program interpreter: /usr/libexec/ld-elf.so.1'; then
    printf 's882: child has no PT_INTERP ld-elf.so.1\n' >&2
    exit 1
fi

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$init" \
    "/child=$out/child" \
    "/usr/lib/libc.so.1=$root/build/libc-test/libc.so.1" \
    "/usr/libexec/ld-elf.so.1=$root/build/libc-test/ld-elf.so.1"

printf 's882-startup-hardening fixture: staged %s\n' "$out/initfs.img"
