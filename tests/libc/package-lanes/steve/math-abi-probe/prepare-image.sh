#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Copy the profile images and install the math ABI probe under /bin.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../.." && pwd)
work=$root/tests/libc/package-lanes/steve/math-abi-probe/work
mkdir -p "$work"
esp=$root/build/x86_64/ravenbsd-x86_64.img
ufs=$root/build/x86_64/0.1.0-ufs-root.img
[ -f "$esp" ] || { echo "math-abi-probe: ESP image missing: $esp" >&2; exit 2; }
[ -f "$ufs" ] || { echo "math-abi-probe: root image missing: $ufs" >&2; exit 2; }
cp -f "$esp" "$work/esp.img"
cp -f "$ufs" "$work/root.img"
if [ -f "$work/mathabi" ]; then
    inject=$root/target/debug/ufs-inject
    [ -x "$inject" ] || { cargo build -q -p ufs-inject; }
    "$inject" --offset 17408 "$work/root.img" put "$work/mathabi" /bin/mathabi --mode 0755
fi
