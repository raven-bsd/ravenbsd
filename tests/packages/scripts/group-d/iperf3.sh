#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# iperf3 group-D test: start the package's own server on loopback, run one real
# one-second client transfer against it, then stop the server. No external
# network is used.
set -eu

cat "$PKG_ROOT/usr/lib/libiperf.so.0" > /lib/libiperf.so.0
usr/bin/iperf3 -s -1 -p 5201 -B 127.0.0.1 > server.log 2>&1 &
server=$!
sleep 1
status=0
usr/bin/iperf3 -c 127.0.0.1 -p 5201 -t 1 > client.log 2>&1 || status=$?
cat client.log
cat server.log >&2
[ "$status" -eq 0 ] || exit "$status"
echo iperf3-loopback-ok
