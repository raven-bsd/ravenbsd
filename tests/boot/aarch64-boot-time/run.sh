#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S806 aarch64 boot-time harness.
#
# Builds the aarch64 release image with `boottime=1`, boots it under QEMU `virt`/TCG with the
# `-cpu max` model the S806 contract names (the release login needs a qualified RNDR seed), and
# measures on the host monotonic clock: loader banner, kernel banner, login, welcome and the
# brush prompt. Every guest `boot-stage:` line is parsed and capped by stagecheck.py.
#
# `--measure-only` records the attribution and the red rows without failing on the DR-72 budget;
# the default mode is the strict gate: every run must reach the prompt, kernel startup must be
# under 1000 ms, and every stage must be inside its cap.
#
# Usage:
#   sh tests/boot/aarch64-boot-time/run.sh [--runs 5] [--timeout 120] [--smp 4]
#   sh tests/boot/aarch64-boot-time/run.sh --measure-only
#   sh tests/boot/aarch64-boot-time/run.sh --image build/aarch64-boot-time/aarch64-boot-time.img --no-build
#
# Exit: 0 the strict gate passed (or the measure-only run completed); 1 a row is red;
#       2 usage, build or infrastructure error.

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/../../.." && pwd -P)
cd "$root"

runs=5
timeout_s=120
smp=4
cpu=max
image=
evidence=
measure_only=0
no_build=0

usage() {
    sed -n 's/^# \{0,1\}//p' "$0" | sed -n '/^Usage:/,/^Exit:/p'
}

refuse() {
    printf 'aarch64-boot-time: %s\n' "$*" >&2
    exit 2
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --runs) runs=${2:?--runs needs a value}; shift 2 ;;
        --timeout) timeout_s=${2:?--timeout needs a value}; shift 2 ;;
        --smp) smp=${2:?--smp needs a value}; shift 2 ;;
        --cpu) cpu=${2:?--cpu needs a value}; shift 2 ;;
        --image) image=${2:?--image needs a value}; shift 2 ;;
        --evidence-dir) evidence=${2:?--evidence-dir needs a value}; shift 2 ;;
        --measure-only) measure_only=1; shift ;;
        --no-build) no_build=1; shift ;;
        --help|-h) usage; exit 0 ;;
        *) usage >&2; refuse "unknown argument: $1" ;;
    esac
done
case "$runs" in ''|*[!0-9]*) refuse "invalid --runs: $runs" ;; esac
case "$timeout_s" in ''|*[!0-9]*) refuse "invalid --timeout: $timeout_s" ;; esac
case "$smp" in ''|*[!0-9]*) refuse "invalid --smp: $smp" ;; esac
[ "$runs" -ge 1 ] || refuse "--runs must be at least 1"
[ "$timeout_s" -ge 1 ] || refuse "--timeout must be at least 1"

command -v qemu-system-aarch64 >/dev/null 2>&1 ||
    refuse "qemu-system-aarch64 is not installed"
code=${RAVEN_AAVMF_CODE:-/usr/share/AAVMF/AAVMF_CODE.fd}
vars=${RAVEN_AAVMF_VARS:-/usr/share/AAVMF/AAVMF_VARS.fd}
[ -r "$code" ] || refuse "AAVMF code not found: $code"
[ -r "$vars" ] || refuse "AAVMF vars not found: $vars"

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
    [ -n "$prjmgmt" ] || refuse "cannot locate ravenbsd-prjmgmt; set --evidence-dir"
    evidence=$prjmgmt/tickets/evidence/artifacts/S806/aarch64-boot-time
fi
mkdir -p "$evidence"

# The parser is the regression test for the emitted stage lines; it must be green before a boot.
PYTHONDONTWRITEBYTECODE=1 timeout 30 python3 "$here/stagecheck_ut.py" >"$evidence/stagecheck-ut.log" 2>&1 ||
    refuse "stagecheck unit tests failed (see $evidence/stagecheck-ut.log)"

if [ -z "$image" ]; then
    image=$root/build/aarch64-boot-time/aarch64-boot-time.img
    if [ "$measure_only" -eq 0 ] && [ -n "$(git status --porcelain)" ]; then
        refuse "worktree is dirty; a strict measurement must bind the image to HEAD"
    fi
    if [ "$no_build" -eq 0 ]; then
        mkdir -p "$(dirname "$image")"
        commit=$(git rev-parse --short HEAD)
        cargo xtask image --arch aarch64 --profile release \
            --cmdline "console=ttyAMA0 boottime=1" --output "$image" \
            >"$evidence/build.log" 2>&1 ||
            refuse "release image build failed (see $evidence/build.log)"
        [ -f "$image" ] || refuse "release image not found: $image"
        printf '%s\n' "$commit" >"$evidence/image-commit.txt"
    fi
fi
[ -f "$image" ] || refuse "image not found: $image"

fingerprint() {
    [ -f "$1" ] || refuse "measured artifact not found: $1"
    printf '%s\t%s\n' "$(sha256sum "$1" | awk '{print $1}')" "$1" >>"$evidence/artifacts.tsv"
}
: >"$evidence/artifacts.tsv"
fingerprint "$image"
fingerprint "$code"

summary=$evidence/summary.tsv
printf 'run\tload1\tloader_ms\tkernel_boot_ms\tone_shot_ms\tlogin_to_prompt_ms\tcomplete_ms\tkernel_id\tstages\texit\n' >"$summary"
printf 'load1=%s\n' "$(cut -d' ' -f1 /proc/loadavg)" >"$evidence/host.txt"
printf 'nproc=%s\n' "$(nproc)" >>"$evidence/host.txt"
qemu-system-aarch64 --version | head -n 1 >>"$evidence/host.txt"

failed=0
measured=0
run=1
while [ "$run" -le "$runs" ]; do
    log=$evidence/run-$run.log
    lines=$evidence/run-$run.lines
    json=$evidence/run-$run.json
    vars_run=$evidence/vars-$run.fd
    cp "$vars" "$vars_run"
    fingerprint "$vars_run"
    load1=$(cut -d' ' -f1 /proc/loadavg)
    result=0
    timeout $((timeout_s + 15)) python3 "$here/measure.py" --log "$log" --lines "$lines" \
        --timeout "$timeout_s" -- \
        qemu-system-aarch64 -M virt,gic-version=2 -cpu "$cpu" -m 512M -smp "$smp" \
        -serial @SERIAL@ -display none -monitor none -no-reboot \
        -semihosting-config enable=on,target=native \
        -drive "if=pflash,format=raw,readonly=on,file=$code" \
        -drive "if=pflash,format=raw,file=$vars_run" \
        -drive "format=raw,file=$image" \
        -nic none -netdev user,id=n0 -global virtio-mmio.force-legacy=false \
        -device virtio-net-device,netdev=n0 >"$json" 2>"$evidence/run-$run.measure.log" ||
        result=$?
    loader_ms=
    kernel_boot_ms=
    one_shot_ms=
    login_to_prompt_ms=
    complete_ms=
    kernel_id=
    if [ -s "$json" ]; then
        loader_ms=$(sed -n 's/.*"loader_ms": \([0-9]*\).*/\1/p' "$json")
        kernel_boot_ms=$(sed -n 's/.*"kernel_boot_ms": \([0-9]*\).*/\1/p' "$json")
        one_shot_ms=$(sed -n 's/.*"one_shot_ms": \([0-9]*\).*/\1/p' "$json")
        login_to_prompt_ms=$(sed -n 's/.*"login_to_prompt_ms": \([0-9]*\).*/\1/p' "$json")
        complete_ms=$(sed -n 's/.*"complete_ms": \([0-9]*\).*/\1/p' "$json")
        kernel_id=$(sed -n 's/.*"kernel_id": "\([^"]*\)".*/\1/p' "$json")
    fi
    stages=0
    if timeout 30 python3 "$here/stagecheck.py" --log "$log" >"$evidence/run-$run.stages.log" 2>&1; then
        stages=1
    fi
    verdict=0
    if [ "$result" -ne 0 ]; then
        verdict=1
        printf 'aarch64-boot-time: run=%s RED: no prompt (measure exit %s)\n' "$run" "$result" >&2
    fi
    if [ -z "$kernel_boot_ms" ]; then
        verdict=1
        printf 'aarch64-boot-time: run=%s RED: no kernel startup measurement\n' "$run" >&2
    else
        measured=$((measured + 1))
    fi
    if [ -n "$kernel_boot_ms" ] && [ "$kernel_boot_ms" -ge 1000 ]; then
        verdict=1
        printf 'aarch64-boot-time: run=%s RED: kernel startup %s ms >= 1000 ms\n' \
            "$run" "$kernel_boot_ms" >&2
    fi
    if [ "$stages" -ne 1 ]; then
        verdict=1
        printf 'aarch64-boot-time: run=%s RED: stage regression (see run-%s.stages.log)\n' \
            "$run" "$run" >&2
    fi
    if [ "$verdict" -ne 0 ]; then
        failed=$((failed + 1))
    fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$run" "$load1" "${loader_ms:-}" "${kernel_boot_ms:-}" "${one_shot_ms:-}" \
        "${login_to_prompt_ms:-}" "${complete_ms:-}" "${kernel_id:-}" "$stages" "$verdict" \
        >>"$summary"
    printf 'aarch64-boot-time: run=%s load1=%s loader_ms=%s kernel_boot_ms=%s one_shot_ms=%s login_to_prompt_ms=%s complete_ms=%s stages=%s verdict=%s\n' \
        "$run" "$load1" "${loader_ms:-none}" "${kernel_boot_ms:-none}" "${one_shot_ms:-none}" \
        "${login_to_prompt_ms:-none}" "${complete_ms:-none}" "$stages" "$verdict"
    run=$((run + 1))
done

kernels=$(awk -F'\t' 'NR > 1 && $4 != "" {print $4}' "$summary" | sort -n)
count=$(printf '%s\n' "$kernels" | awk 'NF {n++} END {print n+0}')
if [ "$count" -gt 0 ]; then
    stats=$(printf '%s\n' "$kernels" | awk '{v[NR]=$1} END {
        median = (NR % 2) ? v[(NR + 1) / 2] : int((v[NR / 2] + v[NR / 2 + 1]) / 2)
        print v[1], median, v[NR]
    }')
    printf 'aarch64-boot-time: kernel_boot_ms min=%s median=%s max=%s (DR-72 < 1000 ms)\n' $stats
    printf 'aarch64-boot-time: kernel_boot_ms min=%s median=%s max=%s\n' $stats >>"$evidence/summary.txt"
fi
printf 'aarch64-boot-time: runs=%s measured=%s failed=%s measure_only=%s evidence=%s\n' \
    "$runs" "$measured" "$failed" "$measure_only" "$evidence"

if [ "$measure_only" -eq 1 ]; then
    [ "$measured" -eq "$runs" ] || exit 1
    exit 0
fi
[ "$failed" -eq 0 ] || exit 1
exit 0
