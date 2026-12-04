#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Boot the NetBSD 10.2 serial installer and have the real NetBSD fsck_ffs -n and dumpfs
# accept a Raven-written journaled UFS2 image.  The guest and the ISO are required; a missing
# guest is a failure, never a skip.
#
# Usage: check-interop.sh --image build/p5f-raven.img [--iso PATH] [--out DIR]
#   NETBSD_ISO  default ISO path: build/netbsd/NetBSD-10.2-amd64-serial.iso

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
image=
iso=${NETBSD_ISO:-$root/build/netbsd/NetBSD-10.2-amd64-serial.iso}
out=$root/build/netbsd-wapbl-interop

while [ $# -gt 0 ]; do
    case "$1" in
        --image) image=$2; shift 2 ;;
        --iso) iso=$2; shift 2 ;;
        --out) out=$2; shift 2 ;;
        *) echo "usage: check-interop.sh --image PATH [--iso PATH] [--out DIR]" >&2; exit 2 ;;
    esac
done

[ -n "$image" ] || { echo "check-interop: --image is required" >&2; exit 2; }
case "$image" in /*) ;; *) image=$root/$image ;; esac
case "$iso" in /*) ;; *) iso=$root/$iso ;; esac
case "$out" in /*) ;; *) out=$root/$out ;; esac

if [ ! -f "$image" ]; then
    echo "check-interop: generating the Raven journaled image with B69_RAVEN_IMAGE=$image"
    ( cd "$root" && B69_RAVEN_IMAGE=$image \
        cargo nextest run -p ufs-core --test wapbl -E 'test(write_raven_interop_image_when_asked)' )
fi
[ -f "$iso" ] || {
    echo "check-interop: NetBSD ISO absent: $iso" >&2
    echo "check-interop: download https://cdn.netbsd.org/pub/NetBSD/images/10.2/NetBSD-10.2-amd64.iso" >&2
    exit 2
}

mkdir -p "$out"
sha256sum "$image" > "$out/image.sha256"
python3 "$(dirname -- "$0")/guest-check.py" --iso "$iso" --image "$image" --out "$out"
echo "check-interop: PASS ($image)"
