#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
# Explicit local test only. Use the reviewed pi4-radio UFS staging tree
# from an SD image build. No firmware goes into an initfs or ESP.
set -eu
umask 077
out=build/fixtures/pi4-radio-firmware
stage=$out/root
package=${PI4_RADIO_STAGING:?provide the pi4-radio rootfs-staging directory}/lib/firmware/cypress
test -d "$package"
rm -rf "$stage"
mkdir -p "$stage/lib/firmware" "$stage/etc/services.d" "$stage/sbin"
cp -Rp "$package" "$stage/lib/firmware/"
wifi=$(cat "$package/SHA256SUMS" "$package"/wifi/* | wc -c)
bt=$(cat "$package/SHA256SUMS" "$package"/bluetooth/* | wc -c)
cp "$1" "$stage/sbin/radio-probe"
cat > "$stage/etc/services.d/radio-probe.toml" <<EOF
name = "radio-probe"
exec = "/sbin/radio-probe"
args = ["radio-probe", "firmware", "$wifi", "$bt"]
needs = ["scheme:file"]
namespace = ["file"]
readiness = "exit"
restart = "never"
EOF
rm -f "$out/root.ufs" "$out/disk.img"
cargo run -q -p ufs-mkfs -- -O 2 -s 16m -T 0 -d "$stage" "$out/root.ufs"
cargo run -q -p raven-k54-mkimage -- "$out/root.ufs" "$out/disk.img"
