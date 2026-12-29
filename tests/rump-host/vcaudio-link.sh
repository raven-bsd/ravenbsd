#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
export RAVEN_QT_ARCH=aarch64 RAVEN_RUMP_DRIVER=vcaudio RAVEN_RUMP_DYNAMIC=1
sh addons/drivers/rump/build.sh
out=build/rump-host-aarch64-vcaudio-dynamic
python3 tests/rump-host/check-vcaudio.py "$out/netbsd"
llvm-readelf -h "$out/bin/rump-host" | grep 'Machine:.*AArch64'
llvm-readelf -h "$out/bin/rump-host" | grep 'Type:.*DYN'
llvm-readelf -d "$out/bin/rump-host" | grep 'NEEDED.*libc.so.1'
for symbol in vcaudio_ca vchiq_init vchiq_intr vchiq_core_initialize vchi_service_open; do
    llvm-nm "$out/bin/rump-host" | grep -E " [DT] $symbol\$"
done
