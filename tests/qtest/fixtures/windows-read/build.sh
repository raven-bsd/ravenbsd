#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the R01 windows/read fixture and pack build/fixtures/windows-read/initfs.img.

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
target_dir=${CARGO_TARGET_DIR:-target}
mkdir -p "$out" "$root/build/qtest/windows-read-target"

# 6 MiB with a known byte on every 4 KiB boundary: first byte `(page % 251) + 1`, body 0xA5,
# last byte 0x5A. The fixture checks every returned window against this pattern.
python3 - "$out/big.bin" <<'PY'
import sys

page = 4096
pages = 1536
body = b"\xa5" * (page - 2)
with open(sys.argv[1], "wb") as handle:
    for index in range(pages):
        handle.write(bytes([(index % 251) + 1]))
        handle.write(body)
        handle.write(b"\x5a")
PY

RUSTFLAGS="$rustflags" \
    cargo build -p raven-initfsd --target "$target" --release

RUSTFLAGS="$rustflags" \
    CARGO_TARGET_DIR="$root/build/qtest/windows-read-target" \
    cargo build --manifest-path tests/qtest/fixtures/windows-read/Cargo.toml \
        --bin windows-read-init --target "$target" --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$root/build/qtest/windows-read-target/$target/release/windows-read-init:0755" \
    "/usr/libexec/initfsd=$root/$target_dir/$target/release/raven-initfsd:0755" \
    "/big.bin=$out/big.bin:0644"
