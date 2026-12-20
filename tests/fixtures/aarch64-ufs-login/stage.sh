#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the 0.1.0-ufs aarch64 qtest pair. The harness runs this from the repository root with
# RAVEN_QT_ARCH set. The writable UFS root becomes the second disk the case attaches.
set -eu

arch=${RAVEN_QT_ARCH:-aarch64}
root=$(pwd)
esp=$root/build/qtest/aarch64-ufs-login-esp.img
disk=$root/build/qtest/aarch64-ufs-login-root.img
mkdir -p "$root/build/qtest"

echo "aarch64-ufs-login-stage: image $arch"
# This case supplies its own ESP, so the harness cannot install boot_cmdline.
# Keep kernel diagnostics on the serial console through the final poweroff.
cargo xtask image --arch "$arch" --profile 0.1.0-ufs \
    --cmdline 'console=ttyAMA0 loglevel=info log_destination=console' --output "$esp"

source_disk=$root/build/$arch/0.1.0-ufs-root.img
if [ ! -f "$source_disk" ]; then
    echo "aarch64-ufs-login-stage: missing $source_disk" >&2
    exit 1
fi
cp "$source_disk" "$disk"
echo "aarch64-ufs-login-stage: ready"
