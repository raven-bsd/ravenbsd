#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S944 loader-search fixture. It builds a dynamic image whose first search directory is empty,
# whose second directory holds `libs944search.so`, and whose `$ORIGIN/lib` holds
# `libs944origin.so`, then stages it with the static runner.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        cc_target=x86_64-unknown-ravenbsd
        rust_target=x86_64-unknown-none
        linker=x86_64.ld
        lld_flag=
        rustflags="-C code-model=small -C relocation-model=static -C lto=no"
        ;;
    aarch64)
        cc_target=aarch64-unknown-ravenbsd
        rust_target=aarch64-unknown-none-softfloat
        linker=aarch64.ld
        lld_flag=-Wl,-m,aarch64linux
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C lto=no"
        ;;
    *)
        printf 'loader-search: unsupported arch %s\n' "$arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/loader-search
gen=$out/gen
mkdir -p "$gen"

sysroot=${RAVENLIBC_SYSROOT:-$root/build/$arch/sysroot}
if [ ! -f "$sysroot/usr/lib/Scrt1.o" ] || [ ! -f "$sysroot/lib/libc.so.1" ]; then
    cargo xtask libc-pack --arch "$arch"
fi
cargo xtask libc-link --arch "$arch"

profile=build/libc-test
mkdir -p "$profile"
cp "$root/build/$arch/ld-elf.so.1" "$profile/ld-elf.so.1"
cp "$root/build/$arch/libc.so.1" "$profile/libc.so.1"
: > "$profile/libc-child"
: > "$profile/libplug.so"

CC=${CC:-clang}
if ! command -v "$CC" >/dev/null 2>&1; then
    printf 'loader-search: %s not found\n' "$CC" >&2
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
    printf 'loader-search: ld.lld not found\n' >&2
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

# The libc-test profile stages an unused /usr/libexec/exec-canary; rebuild it for this arch.
canary=build/fixtures/exec-canary/exec-canary
case "$arch" in
    x86_64) canary_machine=X86-64 ;;
    aarch64) canary_machine=AArch64 ;;
esac
if [ ! -f "$canary" ] || ! "$readelf" -h "$canary" 2>/dev/null | grep -q "$canary_machine"; then
    rm -rf build/fixtures/exec-canary/target
    sh tests/fixtures/exec-canary/build.sh
fi

common="--target=$cc_target --sysroot=$sysroot -std=gnu11 -O1 -g0 -D__ravenbsd__=1 -D__unix__=1"
fixture=tests/fixtures/loader-search

"$CC" $common -fPIC -fuse-ld=lld $lld_flag -nostdlib -shared \
    -Wl,-soname,libs944search.so -o "$gen/libs944search.so" "$fixture/s944-search.c"
"$CC" $common -fPIC -fuse-ld=lld $lld_flag -nostdlib -shared \
    -Wl,-soname,libs944origin.so -o "$gen/libs944origin.so" "$fixture/s944-origin.c"

"$CC" $common -fPIE -c "$fixture/s944-main.c" -o "$gen/s944-main.o"
"$CC" $common -fuse-ld=lld $lld_flag \
    -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
    -Wl,--image-base=0x400000 -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    -Wl,--enable-new-dtags '-Wl,-rpath,/tmp/s944/first:/tmp/s944/second:$ORIGIN/lib' \
    "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$gen/s944-main.o" \
    -L"$gen" -ls944search -ls944origin \
    -L"$sysroot/lib" -L"$sysroot/usr/lib" -Wl,--no-as-needed -lc -Wl,--as-needed \
    "$sysroot/usr/lib/crtn.o" -o "$gen/s944-main"

if ! "$readelf" -h "$gen/s944-main" | grep -q 'Type:.*DYN'; then
    printf 'loader-search: target is not ET_DYN\n' >&2
    exit 1
fi
if ! "$readelf" -l "$gen/s944-main" |
    grep -q 'Requesting program interpreter: /usr/libexec/ld-elf.so.1'; then
    printf 'loader-search: target has no PT_INTERP ld-elf.so.1\n' >&2
    exit 1
fi
for needed in libs944search.so libs944origin.so; do
    if ! "$readelf" -d "$gen/s944-main" | grep -q "NEEDED.*$needed"; then
        printf 'loader-search: target does not need %s\n' "$needed" >&2
        exit 1
    fi
done
if ! "$readelf" -d "$gen/s944-main" | grep -q 'NEEDED.*libc'; then
    printf 'loader-search: target must need libc.so.1\n' >&2
    exit 1
fi
if ! "$readelf" -d "$gen/s944-main" | grep -q 'RUNPATH.*/tmp/s944/first:/tmp/s944/second:\$ORIGIN/lib'; then
    printf 'loader-search: target has no ordered DT_RUNPATH with $ORIGIN\n' >&2
    exit 1
fi

target_dir=$out/target
RUSTFLAGS="$rustflags -C link-arg=-T$root/userland/linker/$linker" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/fixtures/loader-search/Cargo.toml \
        --bin raven-s944-init --target "$rust_target" --release
cp "$root/$target_dir/$rust_target/release/raven-s944-init" "$profile/libc-test"

rm -f tests/fixtures/loader-search/Cargo.lock
