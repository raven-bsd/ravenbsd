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
genet=${RAVEN_GENET_PACKAGE:-build/rump-host-aarch64-genet}
# Use the donor's full MII declarations but the current shared KPI headers.
mkdir -p "$out/genet/net"
cp "$genet/include/net/if_media.h" "$out/genet/net/"
clang -D_KERNEL=1 -DRUMP_HOST_GENET -include genet_phy.h -Itests/rump-host/include -I"$out/genet" $cflags -I"$genet/include" -I"$genet/src/genet" \
    tests/rump-host/nic_wait.c addons/drivers/rump/src/kpi.c \
    addons/drivers/rump/src/bus_dma.c addons/drivers/rump/src/callout.c \
    addons/drivers/rump/src/nic_ring.c -Wl,--gc-sections -o "$out/nic_wait"
"$out/nic_wait"
clang -D_KERNEL=1 -DRUMP_HOST_GENET -include genet_phy.h -Itests/rump-host/include -I"$out/genet" $cflags \
    -I"$genet/include" -I"$genet/src/genet" -include rump_kpi.h -Wno-macro-redefined \
    tests/rump-host/genet_carrier.c addons/drivers/rump/src/kpi.c \
    addons/drivers/rump/src/net.c addons/drivers/rump/src/device_services.c \
    addons/drivers/rump/src/host_services.c addons/drivers/rump/src/callout.c "$genet/src/genet/mii.c" \
    "$genet/src/genet/mii_physubr.c" "$genet/src/genet/if_media.c" \
    -Wl,--gc-sections -o "$out/genet_carrier"
"$out/genet_carrier"
clang -Itests/rump-host/include $cflags tests/rump-host/platform.c addons/drivers/rump/src/platform.c \
    -o "$out/platform"
"$out/platform"
clang $cflags tests/rump-host/ethernet.c addons/drivers/rump/src/net.c \
    addons/drivers/rump/src/mbuf.c -Wl,--gc-sections -o "$out/ethernet"
"$out/ethernet"
clang -D_KERNEL=1 -Itests/rump-host/include $cflags tests/rump-host/logging.c \
    addons/drivers/rump/src/kpi.c -Wl,--gc-sections -o "$out/logging"
"$out/logging"
