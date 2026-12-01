#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# dropbear seed test: start the daemon, observe that its listening socket
# accepts a real SSH handshake from inside the guest, then stop it. The
# connection can only reach "Permission denied" once the listener answered and
# the key exchange completed; -R generates throwaway host keys in memory so the
# test needs no persistent state.
set -eu

usr/sbin/dropbear -R -p 127.0.0.1:2222 -F -E > dropbear.log 2>&1 &
pid=$!
sleep 2
reply=$(/bin/ssh -p 2222 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
    -o BatchMode=yes -o ConnectTimeout=5 root@127.0.0.1 true 2>&1 || true)
kill "$pid" 2>/dev/null || true
wait "$pid" 2>/dev/null || true
case "$reply" in
    *"Permission denied"*) echo service-listening ;;
    *) echo "no-listener: $reply"; exit 1 ;;
esac
