#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the rump host add-on and stage the vioif devd-test fixture.  devd
# matches QEMU's virtio-net-pci function (1af4:1041), transfers BAR4, the
# configuration page, the DMA window and the legacy IRQ, and runs
# /sbin/rump-host as a separate process.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
if [ "$arch" != x86_64 ]; then
    echo "rump-vioif fixture: x86_64 only" >&2
    exit 77
fi

sh addons/drivers/rump/build.sh

out=build/fixtures/rump-vioif
mkdir -p "$out"
cargo xtask initfs --arch "$arch" --profile devd-test > /dev/null
cp build/"$arch"/initfs.img "$out/base.img"
cargo build -q -p raven-b70-overlay

target_dir=${CARGO_TARGET_DIR:-$root/target}
"$target_dir/debug/raven-b70-overlay" \
    "$out/base.img" \
    "$out/initfs.img" \
    "/sbin/rump-host=$root/build/rump-host/bin/rump-host" \
    "/etc/drivers.toml=$root/tests/rump-host/vioif/drivers.conf" \
    "/etc/services.d/devd.toml=$root/tests/rump-host/vioif/devd.manifest"
echo "rump-vioif fixture: $out/initfs.img"
