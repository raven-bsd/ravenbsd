#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# nsd K600-133 test: parse a real zone with the built nsd-checkzone, start the
# built server on loopback with its remote-control keys and ask it for status
# through its own nsd-control client. No external network is used.
set -eu

work=/tmp/k600-nsd
rm -rf "$work"
mkdir -p "$work"
cat > "$work/zone" <<'EOF'
$ORIGIN example.test.
$TTL 60
@ IN SOA ns.example.test. host.example.test. 1 60 60 60 60
@ IN NS ns.example.test.
ns IN A 127.0.0.1
www IN A 127.0.0.1
EOF

usr/sbin/nsd-checkzone example.test "$work/zone" > "$work/check.out" 2>&1
case "$(cat "$work/check.out")" in
    *'is ok'*) ;;
    *)
        cat "$work/check.out" >&2
        exit 1
        ;;
esac

usr/sbin/nsd-control-setup -d "$work" > "$work/setup.out" 2>&1
cat > "$work/nsd.conf" <<EOF
server:
    ip-address: 127.0.0.1
    port: 5355
    do-ip6: no
    username: ""
    chroot: ""
    zonesdir: "$work"
    pidfile: "$work/nsd.pid"
    database: "$work/nsd.db"
    xfrdfile: "$work/xfrd.state"
    logfile: "$work/nsd.log"

remote-control:
    control-enable: yes
    control-interface: 127.0.0.1
    control-port: 8953
    server-key-file: "$work/nsd_server.key"
    server-cert-file: "$work/nsd_server.pem"
    control-key-file: "$work/nsd_control.key"
    control-cert-file: "$work/nsd_control.pem"

zone:
    name: example.test
    zonefile: "$work/zone"
EOF

usr/sbin/nsd -c "$work/nsd.conf" -d > "$work/nsd.out" 2>&1 &
daemon=$!
status=0
tries=0
while [ "$tries" -lt 15 ]; do
    if usr/sbin/nsd-control -c "$work/nsd.conf" status > "$work/status.out" 2>&1; then
        break
    fi
    sleep 1
    tries=$((tries + 1))
done
case "$(cat "$work/status.out" 2>/dev/null)" in
    *'is running'*) ;;
    *) status=1 ;;
esac
kill "$daemon" 2>/dev/null || true
wait "$daemon" 2>/dev/null || true
if [ "$status" -ne 0 ]; then
    cat "$work/nsd.out" >&2
    cat "$work/status.out" >&2 || true
    exit 1
fi
echo nsd-zone-control-ok
