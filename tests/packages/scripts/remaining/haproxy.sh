#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# haproxy K600-133 test: validate a real configuration with the built binary,
# run it on loopback and fetch its own statistics page. HAProxy ships no
# client, so the page is fetched from the local listener with the image curl;
# no external host or network is used.
set -eu

work=/tmp/k600-haproxy
rm -rf "$work"
mkdir -p "$work"
cat > "$work/haproxy.cfg" <<'EOF'
global
    daemon

defaults
    mode http
    timeout connect 2s
    timeout client 5s
    timeout server 5s

frontend stats
    bind 127.0.0.1:18080
    mode http
    stats enable
    stats uri /stats
EOF

usr/sbin/haproxy -c -f "$work/haproxy.cfg"
usr/sbin/haproxy -db -f "$work/haproxy.cfg" > "$work/haproxy.log" 2>&1 &
daemon=$!
tries=0
while [ "$tries" -lt 10 ]; do
    if /bin/curl -s -o "$work/stats.html" "http://127.0.0.1:18080/stats" 2>/dev/null; then
        break
    fi
    sleep 1
    tries=$((tries + 1))
done
status=0
case "$(cat "$work/stats.html" 2>/dev/null)" in
    *'Statistics Report'*) ;;
    *) status=1 ;;
esac
kill "$daemon" 2>/dev/null || true
wait "$daemon" 2>/dev/null || true
if [ "$status" -ne 0 ]; then
    cat "$work/haproxy.log" >&2
    cat "$work/stats.html" >&2 || true
    exit 1
fi
echo haproxy-loopback-ok
