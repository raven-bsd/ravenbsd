#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# nmap K600-133 test: a real TCP connect scan of the loopback interface. The
# image sshd listens on 127.0.0.1:22, so an open port is the expected result;
# only the localhost interface is touched, never an external host.
set -eu

work=/tmp/k600-nmap
rm -rf "$work"
mkdir -p "$work"
status=0
usr/bin/nmap --datadir "$PKG_ROOT/usr/share/nmap" -sT -Pn -n -p 22 \
    --max-retries 1 --host-timeout 15s 127.0.0.1 > "$work/scan.txt" 2>&1 || status=$?
if [ "$status" -ne 0 ]; then
    cat "$work/scan.txt" >&2
    exit "$status"
fi
case "$(cat "$work/scan.txt")" in
    *'22/tcp open'*) echo nmap-loopback-open ;;
    *)
        cat "$work/scan.txt" >&2
        exit 1
        ;;
esac
