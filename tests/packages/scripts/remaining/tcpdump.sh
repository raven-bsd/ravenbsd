#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# tcpdump K600-133 test: capture one ICMP packet on the loopback interface
# with the built tcpdump, generate the packet with the image ping, then read
# the capture back through tcpdump. Only the loopback interface is captured.
set -eu

work=/tmp/k600-tcpdump
rm -rf "$work"
mkdir -p "$work"
usr/bin/tcpdump -i lo -n -c 1 -w "$work/cap.pcap" 'icmp' > "$work/tcpdump.out" 2>&1 &
daemon=$!
sleep 1
/sbin/ping -c 1 127.0.0.1 > /dev/null 2>&1 || true
tries=0
while [ "$tries" -lt 5 ]; do
    kill -0 "$daemon" 2>/dev/null || break
    sleep 1
    tries=$((tries + 1))
done
kill "$daemon" 2>/dev/null || true
wait "$daemon" 2>/dev/null || true
if [ ! -s "$work/cap.pcap" ]; then
    cat "$work/tcpdump.out" >&2
    exit 1
fi
usr/bin/tcpdump -r "$work/cap.pcap" -n > "$work/read.out" 2>&1
case "$(cat "$work/read.out")" in
    *ICMP*) echo tcpdump-loopback-capture-ok ;;
    *)
        cat "$work/read.out" >&2
        exit 1
        ;;
esac
