#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S945 loader-map fixture. It builds a dynamic image with one large non-executable DSO segment,
# stages the image and the DSO for the runner, and installs the runner as the one-shot libc-test
# service.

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
        printf 'loader-map: unsupported arch %s\n' "$arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/loader-map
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
    printf 'loader-map: %s not found\n' "$CC" >&2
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
    printf 'loader-map: ld.lld not found\n' >&2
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
fixture=tests/fixtures/loader-map

"$CC" $common -fPIC -fuse-ld=lld $lld_flag -nostdlib -shared \
    -Wl,-soname,libs945big.so -Wl,-z,separate-loadable-segments \
    -o "$gen/libs945big.so" "$fixture/s945-big.c"

"$CC" $common -fPIE -c "$fixture/s945-main.c" -o "$gen/s945-main.o"
"$CC" $common -fuse-ld=lld $lld_flag \
    -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
    -Wl,--image-base=0x400000 -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    -Wl,--enable-new-dtags '-Wl,-rpath,/tmp/s945' \
    "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$gen/s945-main.o" \
    -L"$gen" -ls945big \
    -L"$sysroot/lib" -L"$sysroot/usr/lib" -Wl,--no-as-needed -lc -Wl,--as-needed \
    "$sysroot/usr/lib/crtn.o" -o "$gen/s945-main"

if ! "$readelf" -h "$gen/s945-main" | grep -q 'Type:.*DYN'; then
    printf 'loader-map: target is not ET_DYN\n' >&2
    exit 1
fi
if ! "$readelf" -l "$gen/s945-main" |
    grep -q 'Requesting program interpreter: /usr/libexec/ld-elf.so.1'; then
    printf 'loader-map: target has no PT_INTERP ld-elf.so.1\n' >&2
    exit 1
fi
if ! "$readelf" -d "$gen/s945-main" | grep -q 'NEEDED.*libs945big.so'; then
    printf 'loader-map: target does not need libs945big.so\n' >&2
    exit 1
fi
if ! "$readelf" -d "$gen/s945-main" | grep -q 'NEEDED.*libc'; then
    printf 'loader-map: target must need libc.so.1\n' >&2
    exit 1
fi
if ! "$readelf" -d "$gen/s945-main" | grep -q 'RUNPATH.*/tmp/s945'; then
    printf 'loader-map: target has no /tmp/s945 run path\n' >&2
    exit 1
fi
big_size=$("$readelf" -lW "$gen/libs945big.so" |
    awk '$1 == "LOAD" && $7 == "R" { print $5; exit }')
if [ -z "$big_size" ] || [ "$((big_size))" -lt 8388608 ]; then
    printf 'loader-map: libs945big.so has no non-executable 8 MiB file segment\n' >&2
    exit 1
fi

target_dir=$out/target
RUSTFLAGS="$rustflags -C link-arg=-T$root/userland/linker/$linker" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/fixtures/loader-map/Cargo.toml \
        --bin raven-s945-init --target "$rust_target" --release
cp "$root/$target_dir/$rust_target/release/raven-s945-init" "$profile/libc-test"

rm -f tests/fixtures/loader-map/Cargo.lock
