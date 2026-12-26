#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# VF01 loader-lazy fixture. It builds the dynamic loader and libc, links a DSO whose non-X
# segment has four file pages with a partial tail and BSS, then stages the runner as the one-shot
# libc-test service.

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
        printf 'loader-lazy: unsupported arch %s\n' "$arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/loader-lazy
crypto=
case "${1:-ramfs}" in
    ramfs) directory=/tmp/vf01; feature= ;;
    ufs|ufs-crypto)
        directory=/ufs/vf01
        feature=ufs
        sh tests/fixtures/k55-ufs/build.sh
        if [ "$1" = ufs-crypto ]; then
            feature=crypto
            crypto=$root/build/tls/$arch/usr/lib/libcrypto.so.3
            if [ ! -f "$crypto" ]; then
                printf 'loader-lazy: run sh addons/tls/build.sh --arch %s first\n' "$arch" >&2
                exit 2
            fi
            disk=build/fixtures/k55-ufs
            cargo run -q -p ufs-mkfs -- -O 2 -s 12m -T 0 "$disk/ufs.img"
            cargo run -q -p ufs-inject -- "$disk/ufs.img" put "$crypto" \
                /vf01/libcrypto.so.3 --mode 0755 --parents
            cargo run -q -p raven-k54-mkimage -- "$disk/ufs.img" "$disk/disk.img"
        fi
        ;;
    *) exit 2 ;;
esac
gen=$out/gen
mkdir -p "$gen"

sysroot=${RAVENLIBC_SYSROOT:-$root/build/$arch/sysroot}
if [ ! -f "$sysroot/usr/lib/Scrt1.o" ] || [ ! -f "$sysroot/lib/libc.so.1" ]; then
    cargo xtask libc-pack --arch "$arch"
fi
cargo xtask libc-link --arch "$arch"

profile=build/libc-test
if [ -n "$feature" ]; then
    profile=build/fixtures/loader-lazy/ufs
fi
mkdir -p "$profile"
cp "$root/build/$arch/ld-elf.so.1" "$profile/ld-elf.so.1"
cp "$root/build/$arch/libc.so.1" "$profile/libc.so.1"
: > "$profile/libc-child"
: > "$profile/libplug.so"

CC=${CC:-clang}
if ! command -v "$CC" >/dev/null 2>&1; then
    printf 'loader-lazy: %s not found\n' "$CC" >&2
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
    printf 'loader-lazy: ld.lld not found\n' >&2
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
if [ -z "$feature" ] && { [ ! -f "$canary" ] || ! "$readelf" -h "$canary" 2>/dev/null | grep -q "$canary_machine"; }; then
    rm -rf build/fixtures/exec-canary/target
    sh tests/fixtures/exec-canary/build.sh
fi

common="--target=$cc_target --sysroot=$sysroot -std=gnu11 -O1 -g0 -D__ravenbsd__=1 -D__unix__=1"
fixture=tests/qtest/fixtures/loader-lazy
dso=$gen/libvf01lazy.so

"$CC" $common -fPIC -fuse-ld=lld $lld_flag -nostdlib -shared \
    -Wl,-soname,libvf01lazy.so -Wl,-z,separate-loadable-segments \
    ${feature:+-DVF01_UFS} \
    -o "$dso" "$fixture/lazy-dso.c"

# Check that the generated DSO still has the intended file/BSS boundary.
symbol_line=$("$readelf" -sW "$dso" | awk '$8 == "vf01_file_data" { print; exit }')
if [ -z "$symbol_line" ]; then
    printf 'loader-lazy: vf01_file_data is missing\n' >&2
    exit 1
fi
symbol_vaddr_hex=$(printf '%s\n' "$symbol_line" | awk '{ print $2 }')

layout=$("$readelf" -lW "$dso" | awk -v sym="$symbol_vaddr_hex" '
    function hex(value,    i, c, digit, result) {
        if (substr(value, 1, 2) == "0x") {
            value = substr(value, 3)
        }
        result = 0
        for (i = 1; i <= length(value); i++) {
            c = tolower(substr(value, i, 1))
            digit = index("0123456789abcdef", c) - 1
            if (digit < 0) {
                return -1
            }
            result = result * 16 + digit
        }
        return result
    }
    $1 == "LOAD" {
        va = hex($3); filesz = hex($5); memsz = hex($6)
        target = hex(sym)
        if (target >= va && target < va + filesz) {
            print filesz, memsz, $7
            exit
        }
    }
')
if [ -z "$layout" ]; then
    printf 'loader-lazy: vf01_file_data has no LOAD segment\n' >&2
    exit 1
fi
set -- $layout
segment_filesz=$1
segment_memsz=$2
segment_flags=$3
file_pages=$(((segment_filesz + 4095) / 4096))
tail=$((file_pages * 4096 - segment_filesz))
if [ "$segment_flags" != "RW" ] || [ "$file_pages" -ne 4 ] || [ "$tail" -le 0 ] || \
    [ "$segment_memsz" -le "$segment_filesz" ]; then
    printf 'loader-lazy: DSO segment is not four file pages with BSS: %s\n' "$layout" >&2
    exit 1
fi

set --
if [ -n "$crypto" ]; then
    set -- "$crypto"
fi
"$CC" $common -fPIE -c "$fixture/lazy-main.c" \
    "-DVF01_DIR=\"$directory\"" ${feature:+-DVF01_UFS} ${crypto:+-DVF01_CRYPTO} \
    -o "$gen/lazy-main.o"
"$CC" $common -fuse-ld=lld $lld_flag \
    -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
    -Wl,--image-base=0x400000 -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    -Wl,--enable-new-dtags "-Wl,-rpath,$directory" \
    "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$gen/lazy-main.o" \
    -L"$gen" -lvf01lazy "$@" \
    -L"$sysroot/lib" -L"$sysroot/usr/lib" -Wl,--no-as-needed -lc -Wl,--as-needed \
    "$sysroot/usr/lib/crtn.o" -o "$gen/lazy-main"

if ! "$readelf" -h "$gen/lazy-main" | grep -q 'Type:.*DYN'; then
    printf 'loader-lazy: target is not ET_DYN\n' >&2
    exit 1
fi
if ! "$readelf" -l "$gen/lazy-main" |
    grep -q 'Requesting program interpreter: /usr/libexec/ld-elf.so.1'; then
    printf 'loader-lazy: target has no PT_INTERP ld-elf.so.1\n' >&2
    exit 1
fi
if ! "$readelf" -d "$gen/lazy-main" | grep -q 'NEEDED.*libvf01lazy.so'; then
    printf 'loader-lazy: target does not need libvf01lazy.so\n' >&2
    exit 1
fi

target_dir=$out/target
RAVEN_VF01_DIR="$directory" RUSTFLAGS="$rustflags -C link-arg=-T$root/userland/linker/$linker" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/qtest/fixtures/loader-lazy/Cargo.toml \
        --bin raven-vf01-init --target "$rust_target" --release ${feature:+--features="$feature"}
if [ -n "$feature" ]; then
    cp "$root/$target_dir/$rust_target/release/raven-vf01-init" build/fixtures/k55-ufs/probe
else
    cp "$root/$target_dir/$rust_target/release/raven-vf01-init" "$profile/libc-test"
fi

rm -f tests/qtest/fixtures/loader-lazy/Cargo.lock
