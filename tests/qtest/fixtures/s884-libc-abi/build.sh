#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S884 target ABI probe. The generator measures the shipped C headers with
# clang for this architecture and writes the assertions; the probe then compiles the
# vendored target `libc` and runs them in QEMU as the libc-test service.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-ravenbsd
        code_model="-C code-model=small"
        linker=xtask/brush-x86_64.ld
        ;;
    aarch64)
        target=aarch64-unknown-ravenbsd
        code_model=
        linker=xtask/brush-aarch64.ld
        ;;
    *)
        echo "s884-libc-abi fixture: unsupported arch $arch" >&2
        exit 2
        ;;
esac

out=$root/build/fixtures/s884-libc-abi
mkdir -p "$out"
generated=$out/generated.rs

# The C authority changes with the shipped headers, the generator, or the module.
cargo run -q -p raven-toolchain-abi --bin s884-generate -- \
    --arch "$arch" --out "$generated"

# The probe links the same static libc the libc-test profile stages.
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
crt=$root/build/$arch
target_dir=$root/build/cargo/s884-libc-abi-$arch
rm -rf "$target_dir"

RUSTUP_TOOLCHAIN=ravenbsd \
S884_GENERATED="$generated" \
RUSTFLAGS="$code_model -C strip=symbols -C relocation-model=static \
    -C link-arg=-z -C link-arg=max-page-size=4096 \
    -C link-arg=-z -C link-arg=common-page-size=4096 \
    -C link-arg=-T$root/$linker -C link-arg=$crt/crt1.o -C link-arg=$crt/crti.o \
    -C link-arg=-L$crt -C link-arg=-lc -C link-arg=$crt/crtn.o" \
cargo build --offline \
    --manifest-path tests/qtest/fixtures/s884-libc-abi/Cargo.toml \
    --target "$target" --release --target-dir "$target_dir"

probe=$target_dir/$target/release/raven-s884-libc-abi
stage=$root/build/libc-test
mkdir -p "$stage"
cp "$probe" "$stage/libc-test"
: > "$stage/libc-child"
: > "$stage/libplug.so"

dynamic=$root/build/$arch/libc.so.1
loader=$root/build/$arch/ld-elf.so.1
dynamic_stale=0
if [ ! -f "$dynamic" ] || [ ! -f "$loader" ]; then
    dynamic_stale=1
elif [ -n "$(find libc/ravenlibc/crates libc/ravenlibc/abi libc/ravenlibc/crt \
    libc/ravenlibc/Cargo.toml -newer "$dynamic" -print -quit 2>/dev/null)" ]; then
    dynamic_stale=1
fi
if [ "$dynamic_stale" -eq 1 ]; then
    cargo xtask libc-link --arch "$arch"
fi
cp "$dynamic" "$stage/libc.so.1"
cp "$loader" "$stage/ld-elf.so.1"

sh tests/libc/target/shape-check.sh "$stage/libc-test"
