#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
out=build/rump-host-tests
inc=${1:-build/rump-host-bwfm/include}
mkdir -p "$out/host-inc/sys"
if [ -f "$inc/../sysroot/usr/include/sys/ioccom.h" ]; then
    cp "$inc/../sysroot/usr/include/sys/ioccom.h" "$out/host-inc/sys/ioccom.h"
fi
cflags="-std=gnu11 -O1 -g -fsanitize=address,undefined -ffunction-sections \
    -fdata-sections -Wl,--gc-sections -D_KERNEL=1 -D__NetBSD__=1 \
    -DRUMP_HOST_BWFM -Wno-macro-redefined -Wno-pointer-sign -DBWFM_HOST_TEST \
    -Itests/rump-host/include -I$out/host-inc -Iaddons/drivers/rump/bwfm-include \
    -I$inc -Iaddons/drivers/rump/include"
clang $cflags tests/rump-host/bwfm_station_ut.c -o "$out/bwfm-station"
clang $cflags tests/rump-host/bwfm_station_profile_ut.c \
    -o "$out/bwfm-station-profile"
"$out/bwfm-station"
"$out/bwfm-station-profile"
