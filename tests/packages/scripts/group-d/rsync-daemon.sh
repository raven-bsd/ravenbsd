#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# rsync group-D service test: start the package's own daemon on loopback, list
# its modules over the rsync protocol (a real listener handshake), then stop it.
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
usr/bin/rsync --daemon --no-detach --config=rsyncd.conf > daemon.log 2>&1 &
daemon=$!
sleep 1
status=0
reply=$(usr/bin/rsync --port=8730 rsync://127.0.0.1:8730/ 2>&1) || status=$?
kill "$daemon" 2>/dev/null || true
if [ "$status" -ne 0 ]; then
    echo "$reply" >&2
    cat daemon.log >&2
    exit "$status"
fi
case "$reply" in
    *data*) echo rsync-daemon-listening ;;
    *)
        echo "no module list: $reply" >&2
        exit 1
        ;;
esac
