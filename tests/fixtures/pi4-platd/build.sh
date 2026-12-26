#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the P12 platd fixture:
#   /init                    raven-init (svcd)
#   /usr/libexec/devd               devd with the root-device grant
#   /usr/libexec/platd              the platform server, launched by devd
#   /usr/bin/plat-client         the plat: scheme checks
# plus the P8 fixture DTB, a platd driver table and the service files.

set -eu

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64) target=x86_64-unknown-none ;;
    aarch64) target=aarch64-unknown-none-softfloat ;;
    *) exit 2 ;;
esac

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

out=build/fixtures/pi4-platd
mkdir -p "$out"
python3 - "$out" <<'PY'
import sys
from pathlib import Path

source = Path("tests/fixtures/pi4-platd/pi4-platd.dtb.hex")
text = "".join(line for line in source.read_text().splitlines() if not line.startswith("#"))
Path(sys.argv[1], "pi4-platd.dtb").write_bytes(bytes.fromhex(text))
PY

target_dir=${CARGO_TARGET_DIR:-target}
rustflags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/$arch.ld"

RUSTFLAGS="$rustflags" \
    cargo build -p raven-init -p raven-devd -p raven-platd -p raven-pi4-platd \
    --target "$target" --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$target_dir/$target/release/raven-init:0755" \
    "/usr/libexec/devd=$target_dir/$target/release/raven-devd:0755" \
    "/usr/libexec/platd=$target_dir/$target/release/raven-platd:0755" \
    "/usr/bin/plat-client=$target_dir/$target/release/pi4-platd-client:0755" \
    "/etc/pi4.dtb=$out/pi4-platd.dtb:0644" \
    "/etc/drivers.toml=$root/tests/fixtures/pi4-platd/etc/drivers.toml:0644" \
    "/etc/services.d/devd.toml=$root/tests/fixtures/pi4-platd/etc/devd.toml:0644" \
    "/etc/services.d/plat-client.toml=$root/tests/fixtures/pi4-platd/etc/plat-client.toml:0644" \
    "/etc/svcd.conf=$root/tests/fixtures/pi4-platd/etc/svcd.conf:0644"
