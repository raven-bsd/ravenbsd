#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the K600-139 two-level DT_NEEDED fixture:
#
#   /usr/libexec/libc-test   dynamic PIE, DT_NEEDED libplug.so, DT_RUNPATH /lib
#   /usr/lib/libplug.so  shared object, DT_NEEDED libc-child, DT_RPATH /bin
#   /usr/libexec/libc-child  the second-level shared object (chain_value/chain_inited)
#
# The libc-test profile stages exactly these three paths, so the chain is proven with the
# profile as-is: the program's dependency is the middle object and the middle object's
# dependency is the deepest one. Both libraries are real ET_DYN objects with constructors.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-${1:-x86_64}}
case $arch in
    x86_64|aarch64) ;;
    *)
        printf 'libc-dynamic-second-level: unsupported architecture %s\n' "$arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/libc-dynamic-second-level
mkdir -p "$out"

# Refresh the generated sysroot, the shared libc and the profile files when they are missing.
sh tests/libc/target/build.sh dynamic "$arch" >/dev/null

sysroot=${RAVENLIBC_SYSROOT:-$root/build/$arch/sysroot}
for file in \
    "$sysroot/libexec/ld-elf.so.1" \
    "$sysroot/lib/libc.so.1" \
    "$sysroot/usr/lib/Scrt1.o" \
    "$sysroot/usr/lib/crti.o" \
    "$sysroot/usr/lib/crtn.o"; do
    if [ ! -f "$file" ]; then
        printf 'libc-dynamic-second-level: missing %s\n' "$file" >&2
        exit 1
    fi
done

CC=${CC:-clang}
if ! command -v "$CC" >/dev/null 2>&1; then
    printf 'libc-dynamic-second-level: %s not found\n' "$CC" >&2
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
    printf 'libc-dynamic-second-level: ld.lld not found\n' >&2
    exit 1
fi

readelf=${READELF:-}
if [ -z "$readelf" ]; then
    if command -v llvm-readelf >/dev/null 2>&1; then
        readelf=llvm-readelf
    else
        readelf=readelf
    fi
fi

fp_flags=
if [ "$arch" = aarch64 ]; then
    fp_flags=-mgeneral-regs-only
    linker_flavor="-Wl,-m,aarch64linux"
else
    fp_flags="-mno-sse -mno-mmx -msoft-float"
    linker_flavor=
fi

compile_pic() {
    # -O0 keeps the static `__attribute__((constructor))` in `.init_array`; clang drops it
    # at -O1 for the unknown OS, which would silently remove the init-order check.
    "$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" \
        -std=gnu11 -O0 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
        -D__ravenbsd__=1 -D__unix__=1 $fp_flags -fPIC \
        -I "$root/libc/ravenlibc/tests/c" -c "$1" -o "$2"
}

compile_pie() {
    "$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" \
        -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
        -D__ravenbsd__=1 -D__unix__=1 $fp_flags -fPIE \
        -I "$root/libc/ravenlibc/tests/c" -c "$1" -o "$2"
}

compile_pic tests/fixtures/libc-dynamic/second-level/chain.c "$out/chain.o"
compile_pic tests/fixtures/libc-dynamic/second-level/mid.c "$out/mid.o"
compile_pie tests/fixtures/libc-dynamic/second-level/main.c "$out/main.o"
"$CC" --target="$arch-unknown-ravenbsd" -c \
    "$root/tests/libc/target/tls-stub.s" -o "$out/tls-stub.o"

builtins=
if [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins=1
fi

# The deepest object. Its file name is the staged /usr/libexec/libc-child path; the SONAME is the
# DT_NEEDED name the middle object records.
"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld $linker_flavor \
    -shared -nostdlib -nostartfiles -Wl,-soname,libc-child \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
    "$out/chain.o" -o "$out/libc-child"

# The middle object. `--disable-new-dtags` keeps DT_RPATH, which the loader searches for this
# object's own dependency (DT_RUNPATH would not apply to a dependency's dependency).
"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld $linker_flavor \
    -shared -nostdlib -nostartfiles -Wl,-soname,libplug.so \
    -Wl,--disable-new-dtags -Wl,-rpath,/bin \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
    "$out/mid.o" "$out/libc-child" -o "$out/libplug.so"

if [ -n "$builtins" ]; then
    "$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld $linker_flavor \
        -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
        -Wl,--image-base=0x400000 -Wl,-rpath,/lib \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
        "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$out/main.o" \
        "$out/tls-stub.o" "$out/libplug.so" \
        -L"$sysroot/lib" -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
        "$sysroot/usr/lib/crtn.o" -o "$out/main"
else
    "$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld $linker_flavor \
        -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
        -Wl,--image-base=0x400000 -Wl,-rpath,/lib \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
        "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$out/main.o" \
        "$out/tls-stub.o" "$out/libplug.so" \
        -L"$sysroot/lib" -L"$sysroot/usr/lib" -lc \
        "$sysroot/usr/lib/crtn.o" -o "$out/main"
fi

if ! "$readelf" -h "$out/main" | grep -q 'Type:.*DYN'; then
    printf 'libc-dynamic-second-level: main is not ET_DYN\n' >&2
    exit 1
fi
if ! "$readelf" -l "$out/main" |
    grep -q 'Requesting program interpreter: /usr/libexec/ld-elf.so.1'; then
    printf 'libc-dynamic-second-level: main has no PT_INTERP ld-elf.so.1\n' >&2
    exit 1
fi
if ! "$readelf" -d "$out/main" | grep -q 'NEEDED.*libplug.so'; then
    printf 'libc-dynamic-second-level: main does not need libplug.so\n' >&2
    exit 1
fi
if ! "$readelf" -d "$out/libplug.so" | grep -q 'NEEDED.*libc-child'; then
    printf 'libc-dynamic-second-level: libplug.so does not need libc-child\n' >&2
    exit 1
fi
if ! "$readelf" -d "$out/libplug.so" | grep -q 'RPATH.*/bin'; then
    printf 'libc-dynamic-second-level: libplug.so has no DT_RPATH /bin\n' >&2
    exit 1
fi

# Stage through the libc-test profile paths that already exist.
cp "$out/main" build/libc-test/libc-test
cp "$out/libplug.so" build/libc-test/libplug.so
cp "$out/libc-child" build/libc-test/libc-child
