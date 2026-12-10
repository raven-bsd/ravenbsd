#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S85i-VIRTIO five-run aarch64 gate for the owned `virtio-mmio` case. The case carries the
# S799 `virtio-rng-device`, so the release shell has a qualified pool and must reach `raven#`.
# Run 1 builds and stages the release image; runs 2..N boot the same image with --no-build.
#
# Usage: sh tests/boot/virtio-mmio/run.sh [--runs N] [--evidence-dir DIR]
# Exit: 0 all runs pass; 1 a run fails; 2 usage or infrastructure error.

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/../../.." && pwd -P)
cd "$root"

runs=5
evidence=${RAVEN_EVIDENCE_DIR:-}

usage() {
    sed -n 's/^# \{0,1\}//p' "$0" | sed -n '/^Usage:/,/^Exit:/p'
}

refuse() {
    printf 'virtio-mmio-gate: %s\n' "$*" >&2
    exit 2
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --runs) runs=${2:?--runs needs a value}; shift 2 ;;
        --evidence-dir) evidence=${2:?--evidence-dir needs a value}; shift 2 ;;
        --help|-h) usage; exit 0 ;;
        *) usage >&2; refuse "unknown argument: $1" ;;
    esac
done
case "$runs" in ''|*[!0-9]*) refuse "invalid --runs: $runs" ;; esac
[ "$runs" -ge 1 ] || refuse "--runs must be at least 1"

find_prjmgmt() {
    base=$1
    while [ "$base" != "/" ]; do
        if [ -d "$base/ravenbsd-prjmgmt/tickets" ]; then
            printf '%s\n' "$base/ravenbsd-prjmgmt"
            return 0
        fi
        base=$(dirname "$base")
    done
    return 1
}

if [ -z "$evidence" ]; then
    prjmgmt=$(find_prjmgmt "$here" || find_prjmgmt "$root") || prjmgmt=
    if [ -z "$prjmgmt" ] && [ -f "$root/DIRECTIVE.md" ]; then
        report=$(awk '/^Report file: /{print $3; exit}' "$root/DIRECTIVE.md")
        case "$report" in
            */tickets/*) prjmgmt=${report%%/tickets/*} ;;
        esac
    fi
    [ -n "$prjmgmt" ] || refuse "cannot locate ravenbsd-prjmgmt; set RAVEN_EVIDENCE_DIR"
    evidence=$prjmgmt/tickets/evidence/artifacts/S85i-VIRTIO
fi
mkdir -p "$evidence"

fail() {
    printf 'virtio-mmio-gate: run=%s FAIL (log %s)\n' "$1" "$2" >&2
    [ ! -s "$2" ] || tail -n 40 "$2" >&2
    exit 1
}

run=1
while [ "$run" -le "$runs" ]; do
    log=$evidence/virtio-mmio-run-$run.log
    if [ "$run" -eq 1 ]; then
        timeout 900 cargo xtask qtest --case virtio-mmio --arch aarch64 >"$log" 2>&1 ||
            fail "$run" "$log"
    else
        timeout 600 cargo xtask qtest --case virtio-mmio --arch aarch64 --no-build --no-pre \
            >"$log" 2>&1 || fail "$run" "$log"
    fi
    cp build/qtest/virtio-mmio.log "$evidence/virtio-mmio-serial-$run.log"
    printf 'virtio-mmio-gate: run=%s PASS\n' "$run"
    run=$((run + 1))
done

printf 'virtio-mmio-gate: %s/%s PASSED\n' "$runs" "$runs"
