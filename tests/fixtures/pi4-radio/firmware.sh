#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
# Explicit local test only. Use the reviewed rpi4-0.1-release UFS staging tree
# from an SD image build. No firmware goes into an initfs or ESP.
set -eu
umask 077
out=build/fixtures/pi4-radio-firmware
stage=$out/root
package=${PI4_RADIO_STAGING:?provide the rpi4-0.1-release rootfs-staging directory}/usr/lib/firmware/cypress
test -d "$package"
rm -rf "$stage"
mkdir -p "$stage/usr/lib/firmware" "$stage/etc/services.d" "$stage/usr/libexec"
cp -Rp "$package" "$stage/usr/lib/firmware/"
wifi=$(cat "$package/SHA256SUMS" "$package"/wifi/* | wc -c)
bt=$(cat "$package/SHA256SUMS" "$package"/bluetooth/* | wc -c)
cp "$1" "$stage/usr/libexec/radio-probe"
cat > "$stage/etc/services.d/radio-probe.toml" <<EOF
name = "radio-probe"
exec = "/usr/libexec/radio-probe"
args = ["radio-probe", "firmware", "$wifi", "$bt"]
needs = ["scheme:file"]
namespace = ["file"]
readiness = "exit"
restart = "never"
EOF
rm -f "$out/root.ufs" "$out/disk.img"
cargo run -q -p ufs-mkfs -- -O 2 -s 16m -T 0 -d "$stage" "$out/root.ufs"
cargo run -q -p raven-k54-mkimage -- "$out/root.ufs" "$out/disk.img"
