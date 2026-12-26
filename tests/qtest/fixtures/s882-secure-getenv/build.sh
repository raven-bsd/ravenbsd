#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S882 secure-getenv fixture. Build the static C probe against the shipped headers and the
# static libc, stage the libc-test profile's dynamic artifacts, and build the static parent that
# writes the setuid and ordinary probe copies into /tmp and starts both through the product
# spawner. The parent takes the libc-test profile's one-shot service slot (/usr/libexec/libc-test).

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        cc_target=x86_64-unknown-ravenbsd
        rust_target=x86_64-unknown-none
        float="-mno-sse -mno-mmx -msoft-float"
        cc_linker_script=tests/libc/target/x86_64.ld
        rust_linker_script=userland/linker/x86_64.ld
        lld_flag=
        rustflags="-C code-model=small -C relocation-model=static -C lto=no"
        ;;
    aarch64)
        cc_target=aarch64-unknown-ravenbsd
        rust_target=aarch64-unknown-none-softfloat
        float=-mgeneral-regs-only
        cc_linker_script=userland/linker/aarch64.ld
        rust_linker_script=userland/linker/aarch64.ld
        lld_flag=-Wl,-m,aarch64linux
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C lto=no"
        ;;
    *)
        printf 's882-secure-getenv: unsupported arch %s\n' "$arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/s882-secure-getenv
gen=$out/gen
mkdir -p "$gen"

sysroot=$root/build/$arch/sysroot
libc_archive=$sysroot/usr/lib/libc.a
stale=0
if [ ! -f "$libc_archive" ]; then
    stale=1
elif [ -n "$(find libc/ravenlibc/crates libc/ravenlibc/abi libc/ravenlibc/crt \
    libc/ravenlibc/Cargo.toml -newer "$libc_archive" -print -quit 2>/dev/null)" ]; then
    stale=1
fi
if [ "$stale" -eq 1 ]; then
    cargo xtask libc-pack --arch "$arch"
fi

CC=${CC:-clang}
if ! command -v "$CC" >/dev/null 2>&1; then
    printf 's882-secure-getenv: %s not found\n' "$CC" >&2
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
    printf 's882-secure-getenv: ld.lld not found\n' >&2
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

"$CC" --target="$cc_target" --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 $float \
    -c tests/qtest/fixtures/s882-secure-getenv/s882-secure-getenv.c \
    -o "$gen/s882-secure-getenv.o"
"$CC" --target="$cc_target" --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 $float -fPIE \
    -c tests/qtest/fixtures/s882-secure-getenv/s882-secure-getenv.c \
    -o "$gen/s882-secure-getenv-pie.o"

builtins=
if [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins="-lclang_rt.builtins"
fi
"$CC" --target="$cc_target" --sysroot="$sysroot" -fuse-ld=lld $lld_flag \
    -nostdlib -nostartfiles -static -T"$cc_linker_script" \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
    "$sysroot/usr/lib/crtbegin.o" "$gen/s882-secure-getenv.o" \
    -L"$sysroot/usr/lib" -lc $builtins \
    "$sysroot/usr/lib/crtend.o" "$sysroot/usr/lib/crtn.o" \
    -o "$gen/s882-secure-getenv"
if ! "$readelf" -h "$gen/s882-secure-getenv" | grep -q 'Type:.*EXEC'; then
    printf 's882-secure-getenv: probe is not a static ET_EXEC\n' >&2
    exit 1
fi

# The dynamic twin runs the same source through the shipped interpreter and libc.so.1, so the
# loader's trust decision and libc's captured state must agree in one process.
"$CC" --target="$cc_target" --sysroot="$sysroot" -fuse-ld=lld $lld_flag \
    -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
    -Wl,--image-base=0x400000 -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    -Wl,--error-limit=0 \
    "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$gen/s882-secure-getenv-pie.o" \
    -L"$sysroot/lib" -L"$sysroot/usr/lib" -lc $builtins \
    "$sysroot/usr/lib/crtn.o" -o "$gen/s882-secure-getenv-dynamic"
if ! "$readelf" -h "$gen/s882-secure-getenv-dynamic" | grep -q 'Type:.*DYN'; then
    printf 's882-secure-getenv: dynamic probe is not ET_DYN\n' >&2
    exit 1
fi
if ! "$readelf" -l "$gen/s882-secure-getenv-dynamic" |
    grep -q 'Requesting program interpreter: /usr/libexec/ld-elf.so.1'; then
    printf 's882-secure-getenv: dynamic probe has no PT_INTERP ld-elf.so.1\n' >&2
    exit 1
fi
if ! "$readelf" -d "$gen/s882-secure-getenv-dynamic" | grep -q 'NEEDED.*libc.so.1'; then
    printf 's882-secure-getenv: dynamic probe does not need libc.so.1\n' >&2
    exit 1
fi

# The libc-test profile stages these four artifacts; the probe is static, so the dynamic pair
# only has to match the interpreter and libc the image packs.
profile=build/libc-test
mkdir -p "$profile"
dynamic_stale=0
if [ ! -f "build/$arch/libc.so.1" ] || [ ! -f "build/$arch/ld-elf.so.1" ]; then
    dynamic_stale=1
elif [ -n "$(find libc/ravenlibc/crates libc/ravenlibc/abi libc/ravenlibc/crt \
    libc/ravenlibc/Cargo.toml -newer "build/$arch/libc.so.1" -print -quit 2>/dev/null)" ]; then
    dynamic_stale=1
fi
if [ "$dynamic_stale" -eq 1 ]; then
    cargo xtask libc-link --arch "$arch"
fi
cp "$root/build/$arch/ld-elf.so.1" "$profile/ld-elf.so.1"
cp "$root/build/$arch/libc.so.1" "$profile/libc.so.1"
: > "$profile/libc-child"
: > "$profile/libplug.so"

# The libc-test profile stages an unused /usr/libexec/exec-canary from build/fixtures/exec-canary.
# That shared build directory is single-arch: switching arch reuses the other target and the
# canary build fails, and a stale foreign ELF is rejected by the image staging check. Rebuild
# it for this arch when needed; this test never runs the canary.
canary=build/fixtures/exec-canary/exec-canary
case "$arch" in
    x86_64) canary_machine=X86-64 ;;
    aarch64) canary_machine=AArch64 ;;
esac
if [ ! -f "$canary" ] || ! "$readelf" -h "$canary" 2>/dev/null | grep -q "$canary_machine"; then
    rm -rf build/fixtures/exec-canary/target
    sh tests/fixtures/exec-canary/build.sh
fi

target_dir=$out/target
RUSTFLAGS="$rustflags -C link-arg=-T$root/$rust_linker_script" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/qtest/fixtures/s882-secure-getenv/Cargo.toml \
        --bin raven-s882-init --target "$rust_target" --release
cp "$root/$target_dir/$rust_target/release/raven-s882-init" "$profile/libc-test"

rm -f tests/qtest/fixtures/s882-secure-getenv/Cargo.lock
