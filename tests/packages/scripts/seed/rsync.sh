#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# rsync service seed test: start the daemon on loopback, list its modules
# over the rsync protocol (a real listener handshake), then stop it.
#
# Readiness is the module listing itself, not a fixed settle: the daemon logs
# "listening" asynchronously, so a one-second sleep races it under load. Poll
# the real client handshake with a bounded number of attempts and report the
# exact guest output if the listener never appears.
set -eu

cat > rsyncd.conf <<'EOF'
port = 8730
address = 127.0.0.1
use chroot = no
pid file = /tmp/k600-rsyncd.pid
log file = /tmp/k600-rsyncd.log
[data]
  path = .
  read only = yes
EOF
mkdir -p data
usr/bin/rsync --daemon --no-detach --config=rsyncd.conf > rsyncd.out 2>&1 &
pid=$!

attempts=0
reply=
while [ "$attempts" -lt 15 ]; do
    reply=$(usr/bin/rsync --contimeout=2 --port=8730 \
        rsync://127.0.0.1:8730/ 2>&1 || true)
    case "$reply" in
        *data*) break ;;
    esac
    attempts=$((attempts + 1))
    if [ "$attempts" -lt 15 ]; then
        sleep 1
    fi
done

kill "$pid" 2>/dev/null || true
wait "$pid" 2>/dev/null || true

case "$reply" in
    *data*) echo service-listening ;;
    *)
        echo "no-listener after $attempts attempt(s): $reply" >&2
        cat rsyncd.out >&2 || true
        cat /tmp/k600-rsyncd.log >&2 || true
        exit 1
        ;;
esac
