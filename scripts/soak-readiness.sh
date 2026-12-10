#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S868 bounded readiness wrapper for the shipped K228 soak harness.
#
#   --dry-run       run the soak supervisor for a short recorded window against the
#                   deterministic serial stand-in and verify start, heartbeat capture,
#                   clean stop, no orphan child and no writes outside the evidence dir.
#   --inject-stall  fall silent after one heartbeat and verify the supervisor reports the
#                   stall within the configured threshold, preserves the failing state and
#                   cleans up.
#
# This never claims the owner 24 h window; the exact owner command is in the runbook under
# tickets/evidence/artifacts/S868/ in ravenbsd-prjmgmt.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd -P)
cd "$root"

usage() {
    cat <<'EOF'
usage: sh scripts/soak-readiness.sh --dry-run [options]
       sh scripts/soak-readiness.sh --inject-stall [options]

  --out DIR        evidence directory (default: build/soak/readiness/<mode>-<utc>)
  --duration S     bounded workload window in seconds
  --interval S     seconds between soak cycles
  --stall S        missing-heartbeat threshold in seconds
  -h, --help       show this help

Defaults: dry-run 60 s window / 20 s cycles; stall injection 30 s window / 5 s cycles
with a 10 s threshold. The stand-in is tests/soak/fake_qemu.py; the owner 24 h run uses
the real qemu-system-x86_64 through `timeout 90000 make soak-24h`.
EOF
}

case ${1:-} in
    --dry-run)
        mode=dry-run
        shift
        ;;
    --inject-stall)
        mode=inject-stall
        shift
        ;;
    -h|--help)
        usage
        exit 0
        ;;
    '')
        usage >&2
        exit 2
        ;;
    *)
        printf 'soak-readiness: unknown argument: %s\n' "$1" >&2
        usage >&2
        exit 2
        ;;
esac

exec python3 tests/soak/soak_readiness.py --mode "$mode" "$@"
