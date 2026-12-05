#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the rump host add-on and stage the devd-test fixture initfs.  devd
# matches QEMU's edu function (1234:11e8), transfers BAR0, the configuration
# page and the legacy IRQ, and runs /sbin/rump-host as a separate process.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
if [ "$arch" != x86_64 ]; then
    echo "rump-host fixture: x86_64 only" >&2
    exit 77
fi

sh addons/drivers/rump/build.sh

out=build/fixtures/rump-host
mkdir -p "$out"
cargo xtask initfs --arch "$arch" --profile devd-test > /dev/null
cp build/"$arch"/initfs.img "$out/base.img"
cargo build -q -p raven-b70-overlay

printf 'stub=1\n' > "$out/rump-host.conf"

target_dir=${CARGO_TARGET_DIR:-$root/target}
"$target_dir/debug/raven-b70-overlay" \
    "$out/base.img" \
    "$out/initfs.img" \
    "/sbin/rump-host=$root/build/rump-host/bin/rump-host" \
    "/etc/drivers.toml=$root/tests/rump-host/drivers.conf" \
    "/etc/services.d/devd.toml=$root/tests/rump-host/devd.manifest" \
    "/etc/rump-host.conf=$out/rump-host.conf"
echo "rump-host fixture: $out/initfs.img"
