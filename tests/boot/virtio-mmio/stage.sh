#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Stage the QEMU `virt` tree used by the S85i-VIRTIO aarch64 qtest. The tree is the
# machine's real DT, not a hand-built first-slot fixture: virtio-net sits on
# virtio-mmio-bus.8 (0x0a001000), so slots a000000..a000e00 are empty device-0
# transports before the device-1 transport. devd must select by DeviceID, not node order.
#
# The qtest image builder reads build/fixtures/virt-dtb/virt.dtb and the generated
# aarch64 drivers.conf from profiles/release.d/release-drivers-aarch64.conf.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

command -v python3 >/dev/null 2>&1 || {
    echo "virtio-mmio: python3 is not installed" >&2
    exit 2
}
[ -f tests/fixtures/virt-dtb/build.sh ] || {
    echo "virtio-mmio: tests/fixtures/virt-dtb/build.sh is missing" >&2
    exit 2
}

sh tests/fixtures/virt-dtb/build.sh aarch64

# `cargo xtask image` runs a fixture build when a profile source under
# build/fixtures/ is missing. It tests the literal `{arch}` source before expansion and would
# therefore rebuild this fixture as x86_64 during aarch64 image assembly, replacing the tree
# below with the single-node generator output. Stage the arch-expanded files at the literal
# path so the image build keeps this tree; the profile copy still resolves to
# build/fixtures/virt-dtb/aarch64.
placeholders='build/fixtures/virt-dtb/{arch}'
mkdir -p "$placeholders"
cp build/fixtures/virt-dtb/aarch64/* "$placeholders/"

dtb=build/fixtures/virt-dtb/virt.dtb
timeout 60 python3 tests/boot/virtio-mmio/generate_dtb.py --out "$dtb"

timeout 60 python3 tests/boot/virtio-mmio/dtb_ut.py --dtb "$dtb"
printf 'virtio-mmio: staged %s\n' "$dtb"
