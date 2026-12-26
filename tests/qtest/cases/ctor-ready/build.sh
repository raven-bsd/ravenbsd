#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S988 constructor fixture. It builds the dynamic parent, its spawned child, the dependency DSO
# and the slow-constructor DSO, stages them with the static runner, and the runner starts the
# parent through the product spawner.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        cc_target=x86_64-unknown-ravenbsd
        rust_target=x86_64-unknown-none
        linker=x86_64.ld
        rustflags="-C code-model=small -C relocation-model=static -C lto=no"
        ;;
    *)
        printf 'ctor-ready: unsupported arch %s\n' "$arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/ctor-ready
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
    printf 'ctor-ready: %s not found\n' "$CC" >&2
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
    printf 'ctor-ready: ld.lld not found\n' >&2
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

common="--target=$cc_target --sysroot=$sysroot -std=gnu11 -O1 -g0 -D__ravenbsd__=1 -D__unix__=1 -Werror=implicit-function-declaration"
fixture=tests/qtest/cases/ctor-ready

"$CC" $common -fPIC -fuse-ld=lld -nostdlib -shared \
    -Wl,-soname,libctorstart.so -o "$gen/libctorstart.so" "$fixture/ctor-start.c"
"$CC" $common -fPIC -fuse-ld=lld -nostdlib -shared \
    -Wl,-soname,libctorrace.so -o "$gen/libctorrace.so" "$fixture/ctor-race.c"

"$CC" $common -fPIE -c "$fixture/ctor-main.c" -o "$gen/ctor-main.o"
"$CC" $common -fuse-ld=lld \
    -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
    -Wl,--image-base=0x400000 -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    -Wl,--export-dynamic -Wl,--enable-new-dtags -Wl,-rpath,/tmp/ctor \
    "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$gen/ctor-main.o" \
    -L"$sysroot/lib" -L"$sysroot/usr/lib" -Wl,--no-as-needed -lc -Wl,--as-needed \
    "$sysroot/usr/lib/crtn.o" -o "$gen/ctor-main"

"$CC" $common -fPIE -c "$fixture/ctor-child.c" -o "$gen/ctor-child.o"
"$CC" $common -fuse-ld=lld \
    -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
    -Wl,--image-base=0x500000 -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    -Wl,--enable-new-dtags -Wl,-rpath,/tmp/ctor \
    "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$gen/ctor-child.o" \
    -L"$gen" -L"$sysroot/lib" -L"$sysroot/usr/lib" -Wl,--no-as-needed \
    -l:libctorstart.so -lc -Wl,--as-needed \
    "$sysroot/usr/lib/crtn.o" -o "$gen/ctor-child"

for image in ctor-main ctor-child; do
    if ! "$readelf" -h "$gen/$image" | grep -q 'Type:.*DYN'; then
        printf 'ctor-ready: %s is not ET_DYN\n' "$image" >&2
        exit 1
    fi
    if ! "$readelf" -l "$gen/$image" |
        grep -q 'Requesting program interpreter: /usr/libexec/ld-elf.so.1'; then
        printf 'ctor-ready: %s has no PT_INTERP ld-elf.so.1\n' "$image" >&2
        exit 1
    fi
done
if ! "$readelf" -d "$gen/ctor-child" | grep -q 'NEEDED.*libctorstart.so'; then
    printf 'ctor-ready: child does not need the constructor DSO\n' >&2
    exit 1
fi
if ! "$readelf" -d "$gen/ctor-main" | grep -q 'NEEDED.*libc'; then
    printf 'ctor-ready: parent must need libc.so.1\n' >&2
    exit 1
fi

target_dir=$out/target
RUSTFLAGS="$rustflags -C link-arg=-T$root/userland/linker/$linker" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/qtest/cases/ctor-ready/Cargo.toml \
        --bin raven-ctor-init --target "$rust_target" --release
cp "$root/$target_dir/$rust_target/release/raven-ctor-init" "$profile/libc-test"

rm -f tests/qtest/cases/ctor-ready/Cargo.lock
