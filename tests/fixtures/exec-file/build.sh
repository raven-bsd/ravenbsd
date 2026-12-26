#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the E06 file-based exec fixture for the exec-file profile:
#   /usr/libexec/libc-test   static driver (failure boundaries, scripts, renamed fd)
#   /usr/libexec/libc-child  >8 MiB dynamic PIE with PT_INTERP ld-elf.so.1
# exec-file adds the RX-tail PIE and its control library to the libc-test service stack.
# The transition driver uses the base profile and does not need those two files.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-${1:-x86_64}}
case "$arch" in
    x86_64)
        fp_flags="-mno-sse -mno-mmx -msoft-float"
        linker_script=$root/tests/libc/target/x86_64.ld
        linker_flavor=
        ;;
    aarch64)
        fp_flags="-mgeneral-regs-only"
        linker_script=$root/userland/linker/aarch64.ld
        linker_flavor="-Wl,-m,aarch64linux"
        ;;
    *)
        echo "exec-file fixture: unsupported architecture $arch" >&2
        exit 2
        ;;
esac

# Refresh/re-stage the sysroot and the dynamic loader/libc for this arch.
sh tests/libc/target/build.sh dynamic "$arch"
RAVEN_QT_ARCH="$arch" sh tests/fixtures/exec-canary/build.sh

sysroot=${RAVENLIBC_SYSROOT:-$root/build/$arch/sysroot}
out=$root/build/libc-test
CC=${CC:-clang}
command -v "$CC" >/dev/null 2>&1 || {
    echo "exec-file fixture: $CC not found" >&2
    exit 77
}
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
    echo "exec-file fixture: ld.lld not found" >&2
    exit 77
fi
readelf=${READELF:-}
if [ -z "$readelf" ]; then
    if command -v llvm-readelf >/dev/null 2>&1; then
        readelf=llvm-readelf
    else
        readelf=readelf
    fi
fi

mkdir -p "$out/obj"

compile() {
    "$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" \
        -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
        -D__ravenbsd__=1 -D__unix__=1 -DE06_TRACE="${E06_TRACE:-0}" \
        -DE06_AUTH_TEST="${E06_AUTH_TEST:-0}" $fp_flags \
        -I "$root/libc/ravenlibc/tests/c" -c "$1" -o "$2"
}

link_static() {
    "$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld $linker_flavor \
        -nostdlib -nostartfiles -static -T"$linker_script" \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
        "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
        "$sysroot/usr/lib/crtbegin.o" "$1" \
        -L"$sysroot/usr/lib" -lc \
        "$sysroot/usr/lib/crtend.o" "$sysroot/usr/lib/crtn.o" -o "$2"
}

compile_pie() {
    src=$1
    obj=$2
    shift 2
    "$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" \
        -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
        -D__ravenbsd__=1 -D__unix__=1 $fp_flags -fPIE \
        -I "$root/libc/ravenlibc/tests/c" "$@" -c "$src" -o "$obj"
}

link_pie() {
    "$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld $linker_flavor \
        -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
        -Wl,--image-base=0x400000 -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
        -Wl,--error-limit=0 \
        "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$1" \
        -L"$sysroot/lib" -L"$sysroot/usr/lib" -lc \
        "$sysroot/usr/lib/crtn.o" -o "$2"
}

if [ "${E06_DRIVER:-driver}" = driver ]; then
    compile_pie "$root/tests/fixtures/exec-file/tail.c" "$out/obj/exec-file-tail.o" -Os
    link_pie "$out/obj/exec-file-tail.o" "$out/obj/exec-file-tail"
    compile_pie "$root/tests/fixtures/exec-file/tail_control.c" "$out/obj/exec-tail-control.o" -fPIC
    "$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld $linker_flavor \
        -nostdlib -nostartfiles -shared -Wl,-soname,exec-tail-control.so \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
        "$out/obj/exec-tail-control.o" -L"$sysroot/lib" -L"$sysroot/usr/lib" -lc \
        -o "$out/obj/exec-tail-control.so"
fi
compile "$root/tests/fixtures/exec-file/${E06_DRIVER:-driver}.c" "$out/obj/exec-file-driver.o"
link_static "$out/obj/exec-file-driver.o" "$out/libc-test"

compile_pie "$root/tests/fixtures/exec-file/large.c" "$out/obj/exec-file-large.o" \
    "-DEXEC_FILE_LOADER_IMAGE=\"$out/ld-elf.so.1\""
link_pie "$out/obj/exec-file-large.o" "$out/libc-child"

if ! "$readelf" -h "$out/libc-child" | grep -q 'Type:.*DYN'; then
    echo "exec-file fixture: large child is not ET_DYN" >&2
    exit 1
fi
if ! "$readelf" -l "$out/libc-child" |
    grep -q 'Requesting program interpreter: /usr/libexec/ld-elf.so.1'; then
    echo "exec-file fixture: large child has no PT_INTERP" >&2
    exit 1
fi
size=$(wc -c < "$out/libc-child")
if [ "$size" -le $((8 * 1024 * 1024)) ] || [ "$size" -gt $((16 * 1024 * 1024)) ]; then
    echo "exec-file fixture: large child size $size outside (>8 MiB, <=16 MiB)" >&2
    exit 1
fi

echo "exec-file fixture: staged $out/libc-test and $out/libc-child ($size bytes)"
