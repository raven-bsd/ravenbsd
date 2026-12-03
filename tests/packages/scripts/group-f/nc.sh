#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# netcat-openbsd group-F test: open one real TCP connection to the image's own
# sshd listener on loopback port 22 and read the SSH identification banner.
# `-w 3` bounds the session; sshd keeps the connection open after the banner.
set -eu

work=/tmp/k600-nc
rm -rf "$work"
mkdir -p "$work"

"$PKG_ROOT/usr/bin/nc" -w 3 127.0.0.1 22 > "$work/banner.txt" 2> "$work/banner.err" || {
    cat "$work/banner.err" >&2
    exit 1
}
[ -s "$work/banner.txt" ] || {
    echo "no SSH banner received" >&2
    exit 1
}
head -c 40 "$work/banner.txt"
echo ""
