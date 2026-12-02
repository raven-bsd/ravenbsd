#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Copy the profile images so the guest can write its own UFS root during a case run, and
# install the K600-135 fixtures under /bin and /opt when they have been built.
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
work=$root/tests/libc/dynamic-loader/work
mkdir -p "$work"
esp=$root/build/x86_64/ravenbsd-x86_64.img
ufs=$root/build/x86_64/0.1.0-ufs-root.img
[ -f "$esp" ] || { echo "dynamic-loader: ESP image missing: $esp" >&2; exit 2; }
[ -f "$ufs" ] || { echo "dynamic-loader: root image missing: $ufs" >&2; exit 2; }
cp -f "$esp" "$work/esp.img"
cp -f "$ufs" "$work/root.img"
if [ -f "$work/hello" ] && [ -f "$work/hello-dyn" ]; then
    inject=$root/target/debug/ufs-inject
    [ -x "$inject" ] || { cargo build -q -p ufs-inject; }
    "$inject" --offset 17408 "$work/root.img" put "$work/hello" /bin/k135hello --mode 0755
    "$inject" --offset 17408 "$work/root.img" mkdir /opt/k600/bin --parents
    "$inject" --offset 17408 "$work/root.img" put "$work/hello-dyn" /opt/k600/bin/k135hello --mode 0755
    if [ -f "$work/ossl" ]; then
        "$inject" --offset 17408 "$work/root.img" put "$work/ossl" /bin/k135ossl --mode 0755
    fi
    if [ -f "$work/stream" ]; then
        "$inject" --offset 17408 "$work/root.img" put "$work/stream" /bin/k135stream --mode 0755
    fi
fi
