#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K661 bootable dtrace diagnostic image gate.
#
# Builds (when missing) and boots `profiles/dtrace-diag.toml`, then drives the
# operator flow over the serial console:
#
#   dtrace -l
#   dtrace -e 1
#   /bin/dtrace-probe
#   dtrace -r 8 -t <tid>
#   dtrace -s
#   exit 0
#
# It asserts the exact probe-list line, the enable line, the probe's own tid, eight
# entry records for that thread, the `dtrace: thread=<tid> read=... shown=8 dropped=0`
# summary, the per-CPU ring statistics and `init exited (0)`. Serial, QEMU and
# summary evidence are written under the prjmgmt `tickets/evidence/artifacts/K661/`
# directory (override with --evidence-dir or RAVEN_EVIDENCE_DIR).
#
# Usage:
#   sh tests/boot/dtrace-diag/run.sh
#   sh tests/boot/dtrace-diag/run.sh --accel tcg
#   sh tests/boot/dtrace-diag/run.sh --no-build
#
# Exit codes: 0 pass; 2 setup; 3 image; 10 boot; 11 list; 12 enable; 13 probe;
# 14 records; 15 summary; 16 guest exit; 17 panic.

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

command -v python3 >/dev/null 2>&1 || {
    echo "run.sh: python3 is required" >&2
    exit 2
}

exec python3 "$here/gate.py" "$@"
