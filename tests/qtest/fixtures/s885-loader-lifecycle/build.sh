#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S885 loader lifecycle fixture. It builds the dynamic test image, the dependency/constructor
# DSOs and a deliberately broken DSO, then stages them with the static runner. The runner
# (Rust) copies the image and libraries into /tmp/s885 and starts the image through the
# product spawner.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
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
        printf 's885-loader-lifecycle: unsupported arch %s\n' "$arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/s885-loader-lifecycle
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
    printf 's885-loader-lifecycle: %s not found\n' "$CC" >&2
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
    printf 's885-loader-lifecycle: ld.lld not found\n' >&2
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
fixture=tests/qtest/fixtures/s885-loader-lifecycle

# Dependency and dependent DSOs. The dependent links the dependency so DT_NEEDED forces the
# dependency-first initialiser order.
"$CC" $common -fPIC -fuse-ld=lld $lld_flag -nostdlib -shared \
    -Wl,-soname,libs885dep.so -o "$gen/libs885dep.so" "$fixture/s885-dep.c"
"$CC" $common -fPIC -c "$fixture/s885-root.c" -o "$gen/s885-root.o"
"$CC" $common -fuse-ld=lld $lld_flag -nostdlib -shared \
    -Wl,-soname,libs885root.so -Wl,-rpath,/tmp/s885 -Wl,--no-as-needed \
    -o "$gen/libs885root.so" "$gen/s885-root.o" -L"$gen" -l:libs885dep.so

# A constructor that re-enters the loader, and the sparse-slot/retry objects.
"$CC" $common -fPIC -fuse-ld=lld $lld_flag -nostdlib -shared \
    -Wl,-soname,libs885ctor.so -o "$gen/libs885ctor.so" "$fixture/s885-ctor.c"
"$CC" $common -fPIC -fuse-ld=lld $lld_flag -nostdlib -shared \
    -Wl,-soname,libs885retry.so -o "$gen/libs885retry.so" "$fixture/s885-retry.c"
"$CC" $common -fPIC -fuse-ld=lld $lld_flag -nostdlib -shared \
    -Wl,-soname,libs885a.so -o "$gen/libs885a.so" "$fixture/s885-a.c"
"$CC" $common -fPIC -fuse-ld=lld $lld_flag -nostdlib -shared \
    -Wl,-soname,libs885b.so -o "$gen/libs885b.so" "$fixture/s885-b.c"
printf 'not an ELF object\n' > "$gen/libs885broken.so"

"$CC" $common -fPIE -c "$fixture/s885-main.c" -o "$gen/s885-main.o"
"$CC" $common -fuse-ld=lld $lld_flag \
    -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
    -Wl,--image-base=0x400000 -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    -Wl,--export-dynamic -Wl,--enable-new-dtags -Wl,-rpath,/tmp/s885 \
    "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$gen/s885-main.o" \
    -L"$sysroot/lib" -L"$sysroot/usr/lib" -Wl,--no-as-needed -lc -Wl,--as-needed \
    "$sysroot/usr/lib/crtn.o" -o "$gen/s885-main"

if ! "$readelf" -h "$gen/s885-main" | grep -q 'Type:.*DYN'; then
    printf 's885-loader-lifecycle: target is not ET_DYN\n' >&2
    exit 1
fi
if ! "$readelf" -l "$gen/s885-main" |
    grep -q 'Requesting program interpreter: /usr/libexec/ld-elf.so.1'; then
    printf 's885-loader-lifecycle: target has no PT_INTERP ld-elf.so.1\n' >&2
    exit 1
fi
if ! "$readelf" -d "$gen/libs885root.so" | grep -q 'NEEDED.*libs885dep.so'; then
    printf 's885-loader-lifecycle: root does not need the dependency\n' >&2
    exit 1
fi
if ! "$readelf" -d "$gen/s885-main" | grep -q 'NEEDED.*libc'; then
    printf 's885-loader-lifecycle: target must need libc.so.1\n' >&2
    exit 1
fi

target_dir=$out/target
RUSTFLAGS="$rustflags -C link-arg=-T$root/userland/linker/$linker" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/qtest/fixtures/s885-loader-lifecycle/Cargo.toml \
        --bin raven-s885-init --target "$rust_target" --release
cp "$root/$target_dir/$rust_target/release/raven-s885-init" "$profile/libc-test"

rm -f tests/qtest/fixtures/s885-loader-lifecycle/Cargo.lock
