#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the VF02 windows/read fixture: the /init reader, the production initfsd and a 6 MiB
# page-patterned /big.bin, packed as build/fixtures/windows-read/initfs.img.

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
        printf 'windows-read: unsupported architecture %s\n' "$arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/windows-read
target_dir=build/qtest/windows-read-target
mkdir -p "$out" "$root/$target_dir"

# Page p starts with (p % 251) + 1, the body is 0xA5 and the entry ends with 0x5A.
python3 - "$out/big.bin" <<'PY'
import sys

page = 4096
size = 6 * 1024 * 1024
image = bytearray([0xA5]) * size
for index in range(size // page):
    image[index * page] = (index % 251) + 1
image[-1] = 0x5A
with open(sys.argv[1], "wb") as handle:
    handle.write(image)
PY

RUSTFLAGS="$rustflags" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build -q --manifest-path tests/qtest/fixtures/windows-read/Cargo.toml \
        --bin windows-read-init --target "$target" --release
RUSTFLAGS="$rustflags" \
    CARGO_TARGET_DIR="$root/$target_dir" \
    cargo build -q -p raven-initfsd --target "$target" --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$root/$target_dir/$target/release/windows-read-init:0755" \
    "/sbin/initfsd=$root/$target_dir/$target/release/raven-initfsd:0755" \
    "/big.bin=$out/big.bin:0644"
