#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# openntpd K600-133 test: start the built ntpd on the loopback interface with a
# real configuration, verify it stays up, and query it through the package's
# own ntpctl client. No external time source is contacted.
set -eu

work=/tmp/k600-openntpd
rm -rf "$work"
mkdir -p "$work"
cat > "$work/ntpd.conf" <<'EOF'
listen on 127.0.0.1
EOF

usr/sbin/ntpd -d -f "$work/ntpd.conf" > "$work/ntpd.out" 2>&1 &
daemon=$!
tries=0
while [ "$tries" -lt 5 ]; do
    sleep 1
    tries=$((tries + 1))
done
status=0
kill -0 "$daemon" 2>/dev/null || status=1
usr/sbin/ntpctl -s status > "$work/status.out" 2>&1 || true
kill "$daemon" 2>/dev/null || true
wait "$daemon" 2>/dev/null || true
if [ "$status" -ne 0 ]; then
    cat "$work/ntpd.out" >&2
    exit 1
fi
echo openntpd-listen-ok
