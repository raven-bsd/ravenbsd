#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"
out=build/fixtures/fs-read-throughput
mkdir -p "$out"
target=x86_64-unknown-none
target_dir=${CARGO_TARGET_DIR:-target}
flags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"
RUSTFLAGS="$flags" cargo build -p raven-posix-fs --bin read-throughput \
    --target "$target" --release
RUSTFLAGS="$flags" cargo build -p raven-initfsd -p raven-ramfsd -p raven-vfsd \
    --target "$target" --release
python3 - "$out/bytes" <<'PY'
import pathlib, sys
pathlib.Path(sys.argv[1]).write_bytes(b"\x5a" * 3_019_776)
PY
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$target_dir/$target/release/read-throughput" \
    "/sbin/initfsd=$target_dir/$target/release/raven-initfsd" \
    "/sbin/ramfsd=$target_dir/$target/release/raven-ramfsd" \
    "/sbin/vfsd=$target_dir/$target/release/raven-vfsd" \
    "/large-read=$out/bytes"
