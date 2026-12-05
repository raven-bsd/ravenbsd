#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S804 aarch64 getty -> login -> brush DTrace chain driver.
#
# Builds (when needed) the trace-on prepared image and the stock trace-off release
# image, runs the deterministic validator tests, then captures N boots per cell at
# the requested SMP and writes the chain, phase attribution and summary rows under
# tickets/evidence/artifacts/S804/ in ravenbsd-prjmgmt. A missing brush prompt is a
# measured FAIL row; only an invalid trace contract or infrastructure error exits 1/2.
#
# Usage:
#   sh tests/boot/boot-attribution/dtrace/run.sh --arch aarch64 --smp 1 --runs 3
#   sh tests/boot/boot-attribution/dtrace/run.sh --arch aarch64 --smp 2 --runs 3 --trace on
#   sh tests/boot/boot-attribution/dtrace/run.sh --arch aarch64 --smp 4 --runs 3 --no-build
#
# Evidence: tickets/evidence/artifacts/S804/ (override with --evidence-dir or
# RAVEN_EVIDENCE_DIR). Exit: 0 every requested run produced a valid chain/attribution
# (boot PASS or FAIL rows); 1 validator or unit test failed; 2 usage/build/infrastructure.

set -eu
export PYTHONDONTWRITEBYTECODE=1

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/../../../.." && pwd -P)
cd "$root"

arch=aarch64
smp=1
runs=3
trace=both
timeout_on=95
timeout_off=35
evidence=${RAVEN_EVIDENCE_DIR:-}
no_build=0

usage() {
    sed -n 's/^# \{0,1\}//p' "$0" | sed -n '/^Usage:/,/^Evidence:/p'
}

refuse() {
    printf 'boot-attribution-dtrace: %s\n' "$*" >&2
    exit 2
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --arch) arch=${2:?--arch needs a value}; shift 2 ;;
        --smp) smp=${2:?--smp needs a value}; shift 2 ;;
        --runs) runs=${2:?--runs needs a value}; shift 2 ;;
        --trace) trace=${2:?--trace needs a value}; shift 2 ;;
        --timeout) timeout_on=${2:?--timeout needs a value}; shift 2 ;;
        --evidence-dir) evidence=${2:?--evidence-dir needs a value}; shift 2 ;;
        --no-build) no_build=1; shift ;;
        --help|-h) usage; exit 0 ;;
        *) usage >&2; refuse "unknown argument: $1" ;;
    esac
done

[ "$arch" = aarch64 ] || refuse "only the aarch64 cell is supported"
case "$smp" in ''|*[!0-9]*) refuse "invalid --smp: $smp" ;; esac
case "$runs" in ''|*[!0-9]*) refuse "invalid --runs: $runs" ;; esac
[ "$smp" -ge 1 ] || refuse "--smp must be at least 1"
[ "$runs" -ge 1 ] || refuse "--runs must be at least 1"
case "$trace" in on|off|both) ;; *) refuse "invalid --trace: $trace" ;; esac

for helper in chain.py chain_ut.py measure_s804.py cell.py; do
    [ -r "$here/$helper" ] || refuse "helper not found: $here/$helper"
done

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
    evidence=$prjmgmt/tickets/evidence/artifacts/S804
fi
mkdir -p "$evidence"

dirty=$(git status --porcelain 2>/dev/null | wc -l | awk '{print $1}')
if [ "$dirty" -ne 0 ] && [ "$no_build" -eq 0 ]; then
    refuse "worktree is dirty; commit the Candidate first (or pass --no-build)"
fi
commit=$(git rev-parse --short HEAD 2>/dev/null) || refuse "cannot read HEAD"
printf 'commit=%s\narch=%s\nsmp=%s\nruns=%s\ntrace=%s\n' \
    "$commit" "$arch" "$smp" "$runs" "$trace" >"$evidence/host.txt"

if [ "$no_build" -eq 0 ]; then
    build_log=$evidence/build.log
    timeout 600 sh tests/fixtures/boot-attribution-dtrace/build.sh --trace "$trace" \
        >"$build_log" 2>&1 ||
        refuse "image build failed (see $build_log)"
fi

unit_log=$evidence/unit-tests.log
{
    printf 'boot-attribution-dtrace: unit tests commit=%s\n' "$commit"
    timeout 60 env PYTHONDONTWRITEBYTECODE=1 python3 "$here/chain_ut.py"
} >"$unit_log" 2>&1 || {
    cat "$unit_log" >&2
    printf 'boot-attribution-dtrace: UNIT FAIL (log %s)\n' "$unit_log" >&2
    exit 1
}

code_vars=${RAVEN_AAVMF_VARS:-/usr/share/AAVMF/AAVMF_VARS.fd}
code=${RAVEN_AAVMF_CODE:-/usr/share/AAVMF/AAVMF_CODE.fd}
[ -r "$code" ] || refuse "AAVMF code not found: $code"
[ -r "$code_vars" ] || refuse "AAVMF vars not found: $code_vars"
command -v qemu-system-aarch64 >/dev/null 2>&1 || refuse "qemu-system-aarch64 is not installed"

qemu_args="-M virt,gic-version=2 -cpu cortex-a72 -m 512M -smp $smp -serial @SERIAL@ -display none -monitor none -no-reboot -semihosting-config enable=on,target=native -drive if=pflash,format=raw,readonly=on,file=$code -drive if=pflash,format=raw,file=@VARS@ -drive format=raw,file=@IMAGE@ -nic none -netdev user,id=n0 -global virtio-mmio.force-legacy=false -device virtio-net-device,netdev=n0"

run_cell() {
    cell=$1
    cap=$2
    image=build/fixtures/boot-attribution-dtrace/aarch64-trace-$cell.img
    [ -f "$image" ] || refuse "image not found: $image"
    cell_log=$evidence/aarch64-$cell-smp$smp.log
    cell_cap=$((runs * (cap + 20) + 60))
    # shellcheck disable=SC2086
    timeout "$cell_cap" python3 "$here/cell.py" \
        --cell "$cell" --smp "$smp" --runs "$runs" --image "$image" \
        --evidence "$evidence" --timeout "$cap" --vars "$code_vars" \
        -- qemu-system-aarch64 $qemu_args >"$cell_log" 2>&1 || {
        code=$?
        cat "$cell_log" >&2
        printf 'boot-attribution-dtrace: cell %s smp %s failed exit=%s (log %s)\n' \
            "$cell" "$smp" "$code" "$cell_log" >&2
        exit 1
    }
    cat "$cell_log"
}

if [ "$trace" = on ] || [ "$trace" = both ]; then
    run_cell on "$timeout_on"
fi
if [ "$trace" = off ] || [ "$trace" = both ]; then
    run_cell off "$timeout_off"
fi

printf 'boot-attribution-dtrace: measured arch=%s smp=%s trace=%s runs=%s commit=%s evidence=%s\n' \
    "$arch" "$smp" "$trace" "$runs" "$commit" "$evidence"
printf 'boot-attribution-dtrace: RESULT measured; a missing brush prompt is a FAIL row, not a skipped row\n'
exit 0
