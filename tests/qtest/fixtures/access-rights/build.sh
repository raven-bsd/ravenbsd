#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S994 access-rights fixture and pack build/fixtures/access-rights/initfs.img.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        rustflags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"
        ;;
    *)
        echo "access-rights fixture: unsupported arch $arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/access-rights
target_dir=${CARGO_TARGET_DIR:-target}
fixture_dir=$root/build/qtest/access-rights-target
archive=$root/build/x86_64/libc.a
mkdir -p "$out"

if [ ! -f "$archive" ] ||
    [ -n "$(find "$root/libc/ravenlibc" -name '*.rs' -newer "$archive" -print -quit)" ]; then
    cargo xtask libc-pack --arch x86_64
fi

RUSTFLAGS="$rustflags" \
    cargo build -p raven-initfsd -p raven-ramfsd -p raven-vfsd \
    --target "$target" --release

# The fixture links libc.a through RUSTFLAGS, which cargo does not track as an input; rebuild the
# fixture target tree so a rebuilt archive always relinks the fixture.
rm -rf "$fixture_dir"

RUSTFLAGS="$rustflags -C link-arg=-L$root/build/x86_64 -C link-arg=-lc" \
    CARGO_TARGET_DIR="$fixture_dir" \
    cargo build --manifest-path tests/qtest/fixtures/access-rights/Cargo.toml \
    --target "$target" --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$fixture_dir/$target/release/raven-access-rights-init" \
    "/usr/libexec/initfsd=$target_dir/$target/release/raven-initfsd" \
    "/usr/libexec/ramfsd=$target_dir/$target/release/raven-ramfsd" \
    "/usr/libexec/vfsd=$target_dir/$target/release/raven-vfsd"
