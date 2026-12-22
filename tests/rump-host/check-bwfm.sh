#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
cd "$root"
out=build/rump-host-tests/bwfm
python3 addons/drivers/rump/stage-driver.py "${RAVEN_NETBSD:?set to NetBSD checkout}" \
    "$out" bwfm 36eddebcc36cb0775aa2962005b9c05419a6ff01
clang -std=gnu11 -ffreestanding -D_KERNEL=1 -Iaddons/drivers/rump/include \
    -I"$out/include" -I"${1:-build/rump-host-aarch64-genet/include}" \
    tests/rump-host/bwfm_wire.c -o "$out/wire"
RAVEN_BWFM_WIRE="$root/$out/wire" cargo test --locked -p pi4-radio --lib \
    donor_sdpcm_event_and_credit_wire -- --ignored
