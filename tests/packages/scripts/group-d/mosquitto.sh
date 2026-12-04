#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# mosquitto group-D test: start the package's own broker on loopback, subscribe
# and publish one message over the MQTT protocol, then stop the broker. No
# external network is used.
set -eu

cat "$PKG_ROOT/usr/lib/libmosquitto.so.1" > /lib/libmosquitto.so.1
cat > m.conf <<'EOF'
listener 18830 127.0.0.1
allow_anonymous true
EOF
usr/sbin/mosquitto -c m.conf > broker.log 2>&1 &
broker=$!
sleep 1
status=0
usr/bin/mosquitto_sub -p 18830 -t k600/topic -C 1 -W 5 > sub.log 2>&1 &
sleep 1
usr/bin/mosquitto_pub -p 18830 -t k600/topic -m k600-hello > pub.log 2>&1 || status=$?
kill "$broker" 2>/dev/null || true
cat pub.log
cat sub.log
cat broker.log >&2
[ "$status" -eq 0 ] || exit "$status"
echo mosquitto-pubsub-ok
