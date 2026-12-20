#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
cd "$root"
inc=${1:-build/rump-host-aarch64-genet/include}
out=build/rump-host-tests
mkdir -p "$out"
cflags="-std=gnu11 -ffreestanding -ffunction-sections -fdata-sections -Iaddons/drivers/rump/include -I$inc"
clang $cflags tests/rump-host/runtime.c addons/drivers/rump/src/bus_dma.c \
    addons/drivers/rump/src/callout.c -Wl,--gc-sections -o "$out/runtime"
"$out/runtime"
clang $cflags -fsanitize=address,undefined tests/rump-host/nic_ring.c \
    addons/drivers/rump/src/nic_ring.c -o "$out/ring"
"$out/ring"
clang -Itests/rump-host/include $cflags tests/rump-host/nic_control.c \
    -Wl,--gc-sections -o "$out/control"
"$out/control"
clang -Itests/rump-host/include $cflags tests/rump-host/nic_wait.c \
    addons/drivers/rump/src/bus_dma.c addons/drivers/rump/src/callout.c \
    addons/drivers/rump/src/nic_ring.c -Wl,--gc-sections -o "$out/nic_wait"
"$out/nic_wait"
clang -Itests/rump-host/include $cflags tests/rump-host/platform.c addons/drivers/rump/src/platform.c \
    -o "$out/platform"
"$out/platform"
clang $cflags tests/rump-host/ethernet.c addons/drivers/rump/src/net.c \
    addons/drivers/rump/src/mbuf.c -Wl,--gc-sections -o "$out/ethernet"
"$out/ethernet"
clang -D_KERNEL=1 -Itests/rump-host/include $cflags tests/rump-host/logging.c \
    addons/drivers/rump/src/kpi.c -Wl,--gc-sections -o "$out/logging"
"$out/logging"
