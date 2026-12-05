#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the FreeBSD-shaped sdhci host and stage the QEMU fixture initfs and
# the raw SD image.  Block 0 and block 1 carry deterministic patterns so the
# host and the runner can hash the exact bytes.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
if [ "$arch" != x86_64 ]; then
    echo "freebsd-host fixture: x86_64 only" >&2
    exit 77
fi

sh addons/drivers/freebsd-host/build.sh

out=build/fixtures/freebsd-host
mkdir -p "$out"
python3 - "$out/disk.img" <<'PY'
import sys

path = sys.argv[1]
block = 512
size = 2 * 1024 * 1024
image = bytearray(size)
image[0:block] = bytes((i * 7 + 3) & 0xff for i in range(block))
image[block:2 * block] = bytes((i * 11 + 5) & 0xff for i in range(block))
with open(path, "wb") as handle:
    handle.write(image)
PY

cargo xtask initfs --arch "$arch" --profile devd-test > /dev/null
cp build/"$arch"/initfs.img "$out/base.img"
cargo build -q -p raven-b70-overlay

target_dir=${CARGO_TARGET_DIR:-$root/target}
"$target_dir/debug/raven-b70-overlay" \
    "$out/base.img" \
    "$out/initfs.img" \
    "/sbin/freebsd-host=$root/build/freebsd-host/freebsd-host" \
    "/etc/drivers.toml=$root/tests/freebsd-host/drivers.conf" \
    "/etc/services.d/devd.toml=$root/tests/freebsd-host/devd.manifest"
echo "freebsd-host fixture: $out/initfs.img"
