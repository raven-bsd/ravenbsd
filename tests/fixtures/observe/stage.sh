#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

# Test the Pi utilities on AArch64 virt using a private copy of the generic UFS root.
set -eu

arch=aarch64
out=build/qtest/observe
mkdir -p "$out"
cargo xtask initfs --arch "$arch" --profile pi4-rootfs
cp "build/$arch/user/raven-kstat-cli" "$out/kstat"
cp "build/$arch/user/raven-observe" "$out/observe"
cp "build/$arch/user/raven-ps" "$out/ps"
cp "build/$arch/user/raven-dmesg" "$out/dmesg"
cargo xtask image --arch "$arch" --profile 0.1.0-ufs --output "$out/esp.img"
cp "build/$arch/0.1.0-ufs-root.img" "$out/root.img"

cargo build -q -p ufs-inject
inject() {
    target/debug/ufs-inject --offset 17408 --size 268435456 \
        "$out/root.img" put "$1" "$2" --mode 0755
}
inject "build/$arch/uutils/uptime" /usr/bin/uptime
inject "$out/kstat" /usr/bin/kstat
inject "$out/ps" /usr/bin/ps
inject "$out/dmesg" /usr/bin/dmesg
sh tests/fixtures/observe/accounting.sh
inject build/fixtures/accounting/accounting /usr/bin/accounting
for name in free vmstat iostat procstat; do
    inject "$out/observe" "/usr/bin/$name"
done
