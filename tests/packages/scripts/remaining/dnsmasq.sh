#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# dnsmasq K600-133 test: validate a real configuration with `--test`, then run
# the package's own daemon on loopback and wait for its "started" log line.
# dnsmasq ships no client, so the answer path has no in-package client to run;
# the listener and configuration path are what this row exercises.
set -eu

work=/tmp/k600-dnsmasq
rm -rf "$work"
mkdir -p "$work"
cat > "$work/dnsmasq.conf" <<'EOF'
port=5354
listen-address=127.0.0.1
bind-interfaces
no-resolv
no-hosts
address=/k600.test/127.0.0.1
log-facility=-
EOF

usr/sbin/dnsmasq --test --conf-file="$work/dnsmasq.conf"
usr/sbin/dnsmasq --conf-file="$work/dnsmasq.conf" --no-daemon --pid-file="$work/pid" > "$work/log" 2>&1 &
daemon=$!
tries=0
while [ "$tries" -lt 10 ]; do
    case "$(cat "$work/log")" in
        *'started, version'*) break ;;
    esac
    sleep 1
    tries=$((tries + 1))
done
status=0
kill -0 "$daemon" 2>/dev/null || status=1
kill "$daemon" 2>/dev/null || true
wait "$daemon" 2>/dev/null || true
if [ "$status" -ne 0 ]; then
    cat "$work/log" >&2
    exit 1
fi
echo dnsmasq-config-and-listen-ok
