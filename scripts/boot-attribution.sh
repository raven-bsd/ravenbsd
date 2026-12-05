#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S802 login-to-brush phase attribution.
#
# Boots the release image with the firmware of the requested architecture, drives
# the getty login, captures every serial line with a host monotonic timestamp and
# attributes the boot to the ordered phase timeline.  A missing brush prompt is a
# measured FAIL row, never a skipped row.
#
# Trace-on/off are matched-source cells: --trace off is the plain boot, --trace on
# adds the existing bounded kernel counters (`k147-trace`, `s125-capturecheck`,
# `s40-teardowncheck`, first 64 events each).  The performance budget is judged
# only on trace-disabled runs (--trace off).  DR-72 is unchanged: a completed
# brush login must be strictly under 5000 ms and kernel startup under 1000 ms.
#
# Usage:
#   sh tests/boot/boot-attribution/run.sh --arch aarch64 --smp 1 --runs 3
#   sh tests/boot/boot-attribution/run.sh --arch aarch64 --smp 2 --runs 3 --trace on
#   sh tests/boot/boot-attribution/run.sh --arch aarch64 --smp 4 --runs 3 --no-build
#
# Evidence: tickets/evidence/artifacts/S802/ in ravenbsd-prjmgmt (override with
# --evidence-dir or RAVEN_EVIDENCE_DIR).  Exit: 0 every requested run produced an
# attribution (boot PASS or FAIL rows); 1 a unit test or attribution failed; 2
# usage, build or infrastructure error.

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/.." && pwd -P)
cd "$root"

arch=aarch64
smp=1
runs=3
timeout_s=60
accel=tcg
trace=off
evidence=${RAVEN_EVIDENCE_DIR:-}
no_build=0
image=
image_commit=
allow_dirty=0

usage() {
    sed -n 's/^# \{0,1\}//p' "$0" | sed -n '/^Usage:/,/^Evidence:/p'
}

refuse() {
    printf 'boot-attribution: %s\n' "$*" >&2
    exit 2
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --arch) arch=${2:?--arch needs a value}; shift 2 ;;
        --smp) smp=${2:?--smp needs a value}; shift 2 ;;
        --runs) runs=${2:?--runs needs a value}; shift 2 ;;
        --timeout) timeout_s=${2:?--timeout needs a value}; shift 2 ;;
        --accel) accel=${2:?--accel needs a value}; shift 2 ;;
        --trace) trace=${2:?--trace needs a value}; shift 2 ;;
        --evidence-dir) evidence=${2:?--evidence-dir needs a value}; shift 2 ;;
        --image) image=${2:?--image needs a value}; shift 2 ;;
        --image-commit) image_commit=${2:?--image-commit needs a value}; shift 2 ;;
        --no-build) no_build=1; shift ;;
        --allow-dirty) allow_dirty=1; shift ;;
        --help|-h) usage; exit 0 ;;
        *) usage >&2; refuse "unknown argument: $1" ;;
    esac
done

case "$arch" in
    x86_64|aarch64) ;;
    *) refuse "unsupported --arch: $arch" ;;
esac
case "$accel" in
    kvm|tcg) ;;
    *) refuse "unsupported --accel: $accel" ;;
esac
if [ "$arch" = aarch64 ] && [ "$accel" = kvm ]; then
    refuse "aarch64 KVM is not a supported QEMU cell; use --accel tcg"
fi
case "$smp" in ''|*[!0-9]*) refuse "invalid --smp: $smp" ;; esac
case "$runs" in ''|*[!0-9]*) refuse "invalid --runs: $runs" ;; esac
case "$timeout_s" in ''|*[!0-9]*) refuse "invalid --timeout: $timeout_s" ;; esac
[ "$smp" -ge 1 ] || refuse "--smp must be at least 1"
[ "$runs" -ge 1 ] || refuse "--runs must be at least 1"
[ "$timeout_s" -ge 1 ] || refuse "--timeout must be at least 1"
case "$trace" in on|off) ;; *) refuse "invalid --trace: $trace (on or off)" ;; esac

attribution=$root/tests/boot/boot-attribution/attribution.py
measure=$root/tests/boot/boot-attribution/measure.py
attribution_ut=$root/tests/boot/boot-attribution/attribution_ut.py
measure_ut=$root/tests/boot/boot-attribution/measure_ut.py
for helper in "$attribution" "$measure" "$attribution_ut" "$measure_ut"; do
    [ -r "$helper" ] || refuse "helper not found: $helper"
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
    evidence=$prjmgmt/tickets/evidence/artifacts/S802
fi
mkdir -p "$evidence"

dirty=$(git status --porcelain 2>/dev/null | wc -l | awk '{print $1}')
if [ "$dirty" -ne 0 ] && [ "$allow_dirty" -ne 1 ]; then
    refuse "worktree is dirty; commit the Candidate first (or pass --allow-dirty)"
fi
commit=$(git rev-parse --short HEAD 2>/dev/null) || refuse "cannot read HEAD"

unit_log=$evidence/unit-tests.log
{
    printf 'boot-attribution: unit tests commit=%s arch=%s smp=%s trace=%s\n' \
        "$commit" "$arch" "$smp" "$trace"
    timeout 60 env PYTHONDONTWRITEBYTECODE=1 python3 "$attribution_ut"
    timeout 30 env PYTHONDONTWRITEBYTECODE=1 python3 "$measure_ut"
} >"$unit_log" 2>&1 || {
    cat "$unit_log" >&2
    printf 'boot-attribution: UNIT FAIL (log %s)\n' "$unit_log" >&2
    exit 1
}

case "$arch" in
    x86_64)
        command -v qemu-system-x86_64 >/dev/null 2>&1 || refuse "qemu-system-x86_64 is not installed"
        code=${RAVEN_OVMF_CODE:-/usr/share/OVMF/OVMF_CODE_4M.fd}
        vars=${RAVEN_OVMF_VARS:-/usr/share/OVMF/OVMF_VARS_4M.fd}
        [ -r "$code" ] || refuse "OVMF code not found: $code"
        [ -r "$vars" ] || refuse "OVMF vars not found: $vars"
        cmdline=console=ttyS0
        ;;
    aarch64)
        command -v qemu-system-aarch64 >/dev/null 2>&1 || refuse "qemu-system-aarch64 is not installed"
        code=${RAVEN_AAVMF_CODE:-/usr/share/AAVMF/AAVMF_CODE.fd}
        vars=${RAVEN_AAVMF_VARS:-/usr/share/AAVMF/AAVMF_VARS.fd}
        [ -r "$code" ] || refuse "AAVMF code not found: $code"
        [ -r "$vars" ] || refuse "AAVMF vars not found: $vars"
        cmdline=console=ttyAMA0
        ;;
esac
if [ "$trace" = on ]; then
    cmdline="$cmdline loglevel=debug k147-trace s125-capturecheck s40-teardowncheck"
else
    cmdline="$cmdline loglevel=info"
fi

out=$evidence/$arch-$trace-smp$smp
mkdir -p "$out"
host_state=$out/host.txt
{
    printf 'commit=%s\n' "$commit"
    printf 'arch=%s\naccel=%s\nsmp=%s\ntrace=%s\n' "$arch" "$accel" "$smp" "$trace"
    printf 'cmdline=%s\n' "$cmdline"
    printf 'timeout_s=%s\nruns=%s\n' "$timeout_s" "$runs"
    printf 'load1=%s\nnproc=%s\n' "$(cut -d' ' -f1 /proc/loadavg)" "$(nproc)"
} >"$host_state"

if [ -z "$image" ]; then
    image=$root/build/boot-attribution/$arch-$trace-release.img
fi
if [ "$no_build" -eq 0 ]; then
    stamp=$image.commit
    wanted="$commit $cmdline"
    cached=
    if [ -f "$image" ] && [ -f "$stamp" ] && [ "$(cat "$stamp")" = "$wanted" ]; then
        cached=1
    fi
    if [ -z "$cached" ]; then
        mkdir -p "$(dirname "$image")"
        build_log=$out/build.log
        timeout 900 cargo xtask image --arch "$arch" --profile release \
            --cmdline "$cmdline" --output "$image" >"$build_log" 2>&1 ||
            refuse "release image build failed (see $build_log)"
        printf '%s\n' "$wanted" >"$stamp"
    fi
fi
[ -f "$image" ] || refuse "image not found: $image"
image_sha=$(sha256sum "$image" | awk '{print $1}')
if [ -z "$image_commit" ]; then
    image_commit=$commit
fi
printf 'image=%s\nimage_sha256=%s\nimage_commit=%s\n' "$image" "$image_sha" "$image_commit" \
    >>"$host_state"

summary=$out/summary.tsv
printf 'run\tboot\tlast_completed\tfirst_missing\tlogin_ms\tprompt_ms\ttotal_ms\tbudget\ttranscript\n' >"$summary"

run=1
clean=0
failed=0
while [ "$run" -le "$runs" ]; do
    log=$out/run-$run.log
    transcript=$out/run-$run.transcript.jsonl
    attr_json=$out/run-$run.attribution.json
    vars_run=$out/vars-$run.fd
    cp "$vars" "$vars_run"
    result=0
    case "$arch" in
        x86_64)
            if [ "$accel" = kvm ]; then
                accel_args="-enable-kvm -cpu host"
            else
                accel_args="-accel tcg"
            fi
            # shellcheck disable=SC2086
            output=$(timeout $((timeout_s + 15)) python3 "$measure" \
                --log "$log" --transcript "$transcript" --timeout "$timeout_s" -- \
                qemu-system-x86_64 -machine q35 -m 512M -smp "$smp" $accel_args \
                -serial @SERIAL@ -display none -monitor none -no-reboot \
                -drive "if=pflash,format=raw,readonly=on,file=$code" \
                -drive "if=pflash,format=raw,file=$vars_run" \
                -drive "format=raw,file=$image" \
                -nic none -netdev user,id=n0 \
                -device virtio-net-pci,netdev=n0,disable-legacy=on) || result=$?
            ;;
        aarch64)
            output=$(timeout $((timeout_s + 15)) python3 "$measure" \
                --log "$log" --transcript "$transcript" --timeout "$timeout_s" -- \
                qemu-system-aarch64 -M virt,gic-version=2 -cpu cortex-a72 -m 512M \
                -smp "$smp" -serial @SERIAL@ -display none -monitor none -no-reboot \
                -semihosting-config enable=on,target=native \
                -drive "if=pflash,format=raw,readonly=on,file=$code" \
                -drive "if=pflash,format=raw,file=$vars_run" \
                -drive "format=raw,file=$image" \
                -nic none -netdev user,id=n0 -global virtio-mmio.force-legacy=false \
                -device virtio-net-device,netdev=n0) || result=$?
            ;;
    esac
    if [ "$result" -ne 0 ]; then
        printf 'boot-attribution: run=%s capture failed exit=%s log=%s\n' "$run" "$result" "$log" >&2
        [ -z "$output" ] || printf '%s\n' "$output" >&2
        exit 2
    fi
    if [ ! -s "$transcript" ]; then
        refuse "run $run produced no transcript: $transcript"
    fi
    timeout 30 python3 "$attribution" --transcript "$transcript" --json >"$attr_json" ||
        refuse "attribution failed for run $run ($transcript)"

    boot=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["boot"])' "$attr_json")
    last=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["last_completed"]["phase"] or "none")' "$attr_json")
    missing=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["first_missing"]["reason"])' "$attr_json")
    login_ms=$(python3 - "$attr_json" <<'PY'
import json, sys
data = json.load(open(sys.argv[1]))
phases = {row["phase"]: row["time_ns"] for row in data["phases"]}
loader = phases.get("loader")
login = phases.get("auth_prompt")
if loader is None or login is None:
    print("na")
else:
    print(int((login - loader) // 1_000_000))
PY
)
    prompt_ms=$(python3 - "$attr_json" <<'PY'
import json, sys
data = json.load(open(sys.argv[1]))
phases = {row["phase"]: row["time_ns"] for row in data["phases"]}
loader = phases.get("loader")
prompt = phases.get("prompt")
if loader is None or prompt is None:
    print("na")
else:
    print(int((prompt - loader) // 1_000_000))
PY
)
    total_ms=$(python3 - "$attr_json" <<'PY'
import json, sys
data = json.load(open(sys.argv[1]))
phases = {row["phase"]: row["time_ns"] for row in data["phases"]}
loader = phases.get("loader")
last = data["phases"][-1]["time_ns"] if data["phases"] else None
if loader is None or last is None:
    print("na")
else:
    print(int((last - loader) // 1_000_000))
PY
)
    budget=na
    if [ "$boot" = PASS ] && [ "$prompt_ms" != na ]; then
        if [ "$prompt_ms" -ge 5000 ]; then budget=over; else budget=within; fi
    fi
    if [ "$boot" = PASS ]; then clean=$((clean + 1)); else failed=$((failed + 1)); fi
    printf 'boot-attribution: run=%s boot=%s last_completed=%s first_missing=%s login_ms=%s prompt_ms=%s budget=%s trace=%s\n' \
        "$run" "$boot" "$last" "$missing" "$login_ms" "$prompt_ms" "$budget" "$trace"
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$run" "$boot" "$last" "$missing" "$login_ms" "$prompt_ms" "$total_ms" "$budget" "$transcript" \
        >>"$summary"
    run=$((run + 1))
done

printf 'boot-attribution: measured arch=%s smp=%s trace=%s runs=%s pass=%s fail=%s commit=%s image=%s summary=%s\n' \
    "$arch" "$smp" "$trace" "$runs" "$clean" "$failed" "$commit" "$image" "$summary"
printf 'boot-attribution: RESULT measured (boot PASS=%s FAIL=%s); a missing prompt is a FAIL row, not a skipped row\n' \
    "$clean" "$failed"
exit 0
