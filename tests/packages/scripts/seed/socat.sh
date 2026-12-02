#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# socat seed test: open one real TCP connection to the image's own sshd
# listener on port 22 and print the SSH identification banner it returns.
#
# `-T 2` is socat's total inactivity timeout; it closes the one-way copy even
# when the second channel's stdin never reaches EOF. Readiness is the banner
# itself: poll the listener with a bounded number of real connections and fail
# with the captured guest output when it never appears. A per-attempt watchdog
# bounds a socat process whose own poll never fires.
set -eu

attempts=0
banner=
while [ "$attempts" -lt 3 ]; do
    usr/bin/socat1 -T 2 -u TCP:127.0.0.1:22 - < /dev/null > banner.out 2>&1 &
    pid=$!
    waited=0
    while [ "$waited" -lt 3 ] && kill -0 "$pid" 2>/dev/null; do
        sleep 1
        waited=$((waited + 1))
    done
    if kill -0 "$pid" 2>/dev/null; then
        kill -9 "$pid" 2>/dev/null || true
    fi
    banner=$(cat banner.out 2>/dev/null || true)
    case "$banner" in
        *SSH-2.0*) break ;;
    esac
    attempts=$((attempts + 1))
done

case "$banner" in
    *SSH-2.0*) printf '%s\n' "$banner" ;;
    *)
        echo "no-banner after $attempts attempt(s): $banner" >&2
        exit 1
        ;;
esac
