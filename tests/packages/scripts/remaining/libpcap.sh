#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# libpcap K600-133 test: the row installs the library, headers and the
# pcap-config helper; libpcap ships no capture client. The helper reports the
# built version and link flags. The loopback capture path is defined by the
# tcpdump entry, which links this library; this row states the limitation.
set -eu

version=$(/bin/brush usr/bin/pcap-config --version)
[ "$version" = "1.10.5" ] || {
    echo "unexpected libpcap version: $version" >&2
    exit 1
}
libs=$(/bin/brush usr/bin/pcap-config --libs)
case "$libs" in
    *-lpcap*) ;;
    *)
        echo "pcap-config does not report the library: $libs" >&2
        exit 1
        ;;
esac
echo libpcap-config-ok
