#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the Linux KPI host and stage the QEMU fixture initfs.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
if [ "$arch" != x86_64 ]; then
    echo "linux-kpi fixture: x86_64 only" >&2
    exit 77
fi

sh addons/drivers/linux-kpi/build.sh

out=build/fixtures/linux-kpi
mkdir -p "$out"
cargo xtask initfs --arch "$arch" --profile devd-test > /dev/null
cp build/"$arch"/initfs.img "$out/base.img"
cargo build -q -p raven-b70-overlay

target_dir=${CARGO_TARGET_DIR:-$root/target}
"$target_dir/debug/raven-b70-overlay" \
    "$out/base.img" \
    "$out/initfs.img" \
    "/sbin/linux-kpi=$root/build/linux-kpi/linux-kpi" \
    "/etc/drivers.toml=$root/tests/linux-kpi/drivers.conf" \
    "/etc/services.d/devd.toml=$root/tests/linux-kpi/devd.manifest"
echo "linux-kpi fixture: $out/initfs.img"
