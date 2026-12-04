#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K432 one-attempt full-stack trace.  Boots the test image built by
# tests/ssh/trace/build.sh, records the host client strace, the guest sshd
# DEBUG3 packet log, the netd tx-debug writes, the QEMU virtio queue trace and
# the serial console, then builds one timeline.
#
# Usage: sh tests/ssh/trace/run.sh
# Outer acceptance timeout: 600 s.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

image=${RAVEN_K432_IMAGE:-build/ssh/trace/k432.img}
out=$(dirname "$image")
[ -f "$image" ] || {
    echo "k432-trace: missing $image; run sh tests/ssh/trace/build.sh" >&2
    exit 3
}

timeout 480 python3 tests/ssh/trace/trace.py
timeout 30 python3 tests/ssh/trace/timeline.py \
    --client-log "$out/host-client.log" \
    --server-log "$out/guest-sshd.log" \
    --serial-log "$out/serial.log" \
    --qemu-trace "$out/qemu-trace.log" \
    --strace "$out/host.strace" \
    --out "$out/timeline.json"
cat "$out/timeline.json"
