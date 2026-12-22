#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
cd "$root"
out=$root/build/rump-host-tests
inc=$root/build/rump-host-bwfm/include
if [ ! -d "$inc/net80211" ]; then
    RAVEN_QT_ARCH=x86_64 RAVEN_RUMP_DRIVER=bwfm \
        RAVEN_BUILTINS=$root/build/rump-host/sysroot/usr/lib/libclang_rt.builtins.a \
        sh addons/drivers/rump/build.sh >/dev/null
fi
mkdir -p "$out/host-inc/sys"
cp "$root/build/rump-host-bwfm/sysroot/usr/include/sys/ioccom.h" "$out/host-inc/sys/ioccom.h"
RUSTFLAGS="-C panic=abort" cargo build --offline --release \
    --manifest-path addons/drivers/rump/sdio-owner/Cargo.toml \
    --target-dir "$out/sdio-owner-host" >/dev/null
owner_lib=$out/sdio-owner-host/release/libraven_sdio_owner.a
clang -std=gnu11 -O1 -g -fsanitize=address,undefined -D_KERNEL=1 -D__NetBSD__=1 -DRUMP_HOST_BWFM \
    -Wno-macro-redefined -Wno-pointer-sign \
    -DBWFM_HOST_TEST -Itests/rump-host/include -I"$out/host-inc" -Iaddons/drivers/rump/bwfm-include -I"$inc" -Iaddons/drivers/rump/include \
    tests/rump-host/bwfm_host.c addons/drivers/rump/src/mbuf.c addons/drivers/rump/src/bwfm_services.c tests/rump-host/bwfm_irq.c \
    "$owner_lib" -o "$out/bwfm-host"
"$out/bwfm-host"
