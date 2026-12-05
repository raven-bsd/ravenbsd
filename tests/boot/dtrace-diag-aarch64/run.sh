#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S801 aarch64 bootable dtrace diagnostic gate.
#
# Builds (when missing) and boots `profiles/dtrace-diag-aarch64.toml`, then drives the
# operator flow over the serial console:
#
#   dtrace -l
#   dtrace -c
#   dtrace -e 1
#   dtrace -e 2
#   /bin/dtrace-probe
#   dtrace -r 8 -t <tid>
#   dtrace -d 1
#   dtrace -d 2
#   dtrace -c
#   dtrace -e 1
#   dtrace -e 2
#   /bin/dtrace-probe
#   dtrace -r 128 -t <tid>
#   dtrace -s
#   exit 0
#
# It asserts the exact probe-list lines, the enable lines, the probe's own tid, eight
# completed entry/return calls for that thread, then the second run's completed calls:
# the deliberately failing syscall's `ret=-78 errno=78` line and a successful
# `THREAD_SELF` return carrying the thread id. The summary's `shown` count must equal
# the printed call lines; the per-CPU statistics and `init exited (0)` are asserted at
# the end. Serial, QEMU and summary evidence are written under
# `tickets/evidence/artifacts/S801/` (override with --evidence-dir or RAVEN_EVIDENCE_DIR).
#
# Usage:
#   sh tests/boot/dtrace-diag-aarch64/run.sh
#   sh tests/boot/dtrace-diag-aarch64/run.sh --accel tcg
#   sh tests/boot/dtrace-diag-aarch64/run.sh --no-build
#
# Exit codes: 0 pass; 2 setup; 3 image; 10 boot; 11 list; 12 enable; 13 probe;
# 14 records; 15 summary; 16 guest exit; 17 panic; 18 return-record.

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

command -v python3 >/dev/null 2>&1 || {
    echo "run.sh: python3 is required" >&2
    exit 2
}

exec python3 "$here/gate.py" "$@"
