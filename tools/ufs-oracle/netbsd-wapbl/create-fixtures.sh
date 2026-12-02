#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Reproduce the NetBSD 10.2 WAPBL clean/dirty fixtures.  The ISO must be the NetBSD 10.2
# amd64 image with `consdev=com0,115200` in boot.cfg; see tests/ufs-vectors/netbsd-wapbl/.
#
# Usage: create-fixtures.sh --iso PATH --out DIR

set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
iso=${NETBSD_ISO:-$root/build/netbsd/NetBSD-10.2-amd64-serial.iso}
out=$root/build/netbsd-wapbl-create

while [ $# -gt 0 ]; do
    case "$1" in
        --iso) iso=$2; shift 2 ;;
        --out) out=$2; shift 2 ;;
        *) echo "usage: create-fixtures.sh --iso PATH --out DIR" >&2; exit 2 ;;
    esac
done
[ -f "$iso" ] || { echo "create-fixtures: ISO absent: $iso" >&2; exit 2; }
python3 "$(dirname -- "$0")/create-fixtures.py" --iso "$iso" --out "$out"
