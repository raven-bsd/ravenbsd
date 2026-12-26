#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Copy the 0.1.0-ufs profile images so the guest can write its own UFS root during a case run,
# and install the K600-138 spawn-stdio probes under /bin.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
work=$root/tests/fixtures/spawn-stdio/work
mkdir -p "$work"
esp=$root/build/x86_64/ravenbsd-x86_64.img
ufs=$root/build/x86_64/0.1.0-ufs-root.img
[ -f "$esp" ] || { echo "spawn-stdio: ESP image missing: $esp" >&2; exit 2; }
[ -f "$ufs" ] || { echo "spawn-stdio: root image missing: $ufs" >&2; exit 2; }
cp -f "$esp" "$work/esp.img"
cp -f "$ufs" "$work/root.img"
inject=$root/target/debug/ufs-inject
[ -x "$inject" ] || { cargo build -q -p ufs-inject; }
for binary in spawn-stdio spawn-stdio-reader; do
    [ -f "$work/$binary" ] || {
        echo "spawn-stdio: fixture $binary missing; run build.sh first" >&2
        exit 2
    }
    "$inject" --offset 17408 "$work/root.img" put "$work/$binary" "/usr/bin/$binary" --mode 0755
done
