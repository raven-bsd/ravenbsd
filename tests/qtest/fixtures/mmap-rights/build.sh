#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S1012 mmap-rights fixture and pack build/fixtures/mmap-rights/initfs.img.
# The fixture links the live libc against the real kernel and starts initfsd, ramfsd and vfsd
# so the file mapping crosses the public libc adapter, the VFS reply and the kernel.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        rustflags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C lto=no -C link-arg=-T$root/userland/linker/aarch64.ld"
        ;;
    *)
        echo "mmap-rights fixture: unsupported arch $arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/mmap-rights
fixture_dir=$root/build/qtest/mmap-rights-target-$arch
archive=$root/build/$arch/libc.a
mkdir -p "$out"

if [ ! -f "$archive" ] ||
    [ -n "$(find "$root/libc/ravenlibc" -name '*.rs' -newer "$archive" -print -quit)" ]; then
    cargo xtask libc-pack --arch "$arch"
fi

# The fixture links libc.a through RUSTFLAGS, which cargo does not track as an input; rebuild the
# fixture target tree so a rebuilt archive always relinks the fixture.
rm -rf "$fixture_dir"

RUSTFLAGS="$rustflags -C link-arg=-L$root/build/$arch -C link-arg=-lc" \
    CARGO_TARGET_DIR="$fixture_dir" \
    cargo build --manifest-path tests/qtest/fixtures/mmap-rights/Cargo.toml \
    --target "$target" --release

RUSTFLAGS="$rustflags" \
    cargo build -p raven-initfsd -p raven-ramfsd -p raven-vfsd \
    --target "$target" --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$fixture_dir/$target/release/raven-mmap-rights:0755" \
    "/fork-alias=$fixture_dir/$target/release/raven-mmap-rights:0755" \
    "/usr/libexec/initfsd=$root/target/$target/release/raven-initfsd:0755" \
    "/usr/libexec/ramfsd=$root/target/$target/release/raven-ramfsd:0755" \
    "/usr/libexec/vfsd=$root/target/$target/release/raven-vfsd:0755"

rm -f tests/qtest/fixtures/mmap-rights/Cargo.lock
