#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# c-ares group-D test: resolve one name with the package's own client. The only
# resolver the image has is the QEMU SLIRP forwarder at 10.0.2.3, which is
# external network and forbidden by the ticket, so the query targets a loopback
# server. The row records the exact result when no local DNS server is present.
set -eu

cat "$PKG_ROOT/usr/lib/libcares.so.2" > /lib/libcares.so.2
usr/bin/adig -s 127.0.0.1 +tries=1 -t A localhost
