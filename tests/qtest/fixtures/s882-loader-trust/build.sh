#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S882 loader-trust fixture. Build the dynamic test image, the trusted/attacker probe libraries
# and the static parent that stages them into /tmp and starts both images through the product
# spawner. The parent takes the libc-test profile's one-shot service slot (/usr/libexec/libc-test).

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
        printf 's882-loader-trust: unsupported arch %s\n' "$arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/s882-loader-trust
gen=$out/gen
mkdir -p "$gen"

sysroot=${RAVENLIBC_SYSROOT:-$root/build/$arch/sysroot}
if [ ! -f "$sysroot/usr/lib/Scrt1.o" ] || [ ! -f "$sysroot/lib/libc.so.1" ]; then
    cargo xtask libc-pack --arch "$arch"
fi
# The image build links the loader itself and rejects a packed copy that differs from
# build/<arch>/ld-elf.so.1, so link the dynamic pair here and stage those exact bytes.
cargo xtask libc-link --arch "$arch"

# The libc-test profile stages these four artifacts; the fixture needs the real interpreter and
# libc, and leaves the unused plugin/child slots empty.
profile=build/libc-test
mkdir -p "$profile"
cp "$root/build/$arch/ld-elf.so.1" "$profile/ld-elf.so.1"
cp "$root/build/$arch/libc.so.1" "$profile/libc.so.1"
: > "$profile/libc-child"
: > "$profile/libplug.so"

CC=${CC:-clang}
if ! command -v "$CC" >/dev/null 2>&1; then
    printf 's882-loader-trust: %s not found\n' "$CC" >&2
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
    printf 's882-loader-trust: ld.lld not found\n' >&2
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

common="--target=$cc_target --sysroot=$sysroot -std=gnu11 -O1 -g0 -D__ravenbsd__=1 -D__unix__=1"

"$CC" $common -fPIC -shared -fuse-ld=lld $lld_flag -nostdlib -Wl,-soname,libs882probe.so -DPROBE_ID=1 \
    -o "$gen/libs882probe-trusted.so" tests/qtest/fixtures/s882-loader-trust/s882-probe.c
"$CC" $common -fPIC -shared -fuse-ld=lld $lld_flag -nostdlib -Wl,-soname,libs882probe.so -DPROBE_ID=2 \
    -o "$gen/libs882probe-env.so" tests/qtest/fixtures/s882-loader-trust/s882-probe.c

"$CC" $common -fPIE -c tests/qtest/fixtures/s882-loader-trust/s882-main.c -o "$gen/s882-main.o"

"$CC" $common -fuse-ld=lld $lld_flag \
    -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
    -Wl,--image-base=0x400000 -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    -Wl,--enable-new-dtags -Wl,-rpath,/tmp/s882-trusted \
    "$gen/s882-main.o" -L"$gen" -l:libs882probe-trusted.so \
    -L"$sysroot/lib" -L"$sysroot/usr/lib" -Wl,--no-as-needed -lc -Wl,--as-needed \
    -o "$gen/s882-main"

if ! "$readelf" -h "$gen/s882-main" | grep -q 'Type:.*DYN'; then
    printf 's882-loader-trust: target is not ET_DYN\n' >&2
    exit 1
fi
if ! "$readelf" -l "$gen/s882-main" |
    grep -q 'Requesting program interpreter: /usr/libexec/ld-elf.so.1'; then
    printf 's882-loader-trust: target has no PT_INTERP ld-elf.so.1\n' >&2
    exit 1
fi
if ! "$readelf" -d "$gen/s882-main" | grep -q 'NEEDED.*libs882probe.so'; then
    printf 's882-loader-trust: target does not need libs882probe.so\n' >&2
    exit 1
fi
if ! "$readelf" -d "$gen/s882-main" | grep -q 'NEEDED.*libc'; then
    printf 's882-loader-trust: target must need libc.so.1 (the loader installs its table)\n' >&2
    exit 1
fi
if ! "$readelf" -d "$gen/s882-main" | grep -q 'RUNPATH.*/tmp/s882-trusted'; then
    printf 's882-loader-trust: target has no DT_RUNPATH /tmp/s882-trusted\n' >&2
    exit 1
fi

target_dir=$out/target
RUSTFLAGS="$rustflags -C link-arg=-T$root/userland/linker/$linker" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build --manifest-path tests/qtest/fixtures/s882-loader-trust/Cargo.toml \
        --bin raven-s882-init --target "$rust_target" --release
cp "$root/$target_dir/$rust_target/release/raven-s882-init" "$profile/libc-test"

rm -f tests/qtest/fixtures/s882-loader-trust/Cargo.lock
