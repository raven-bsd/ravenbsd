#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S805 x86_64 boot-time regression: build the release image and boot it under KVM and TCG with
# the qualified release CPU feature set. Each run must reach the brush prompt with kernel startup
# under 1000 ms and boot/complete under 5000 ms. The stage rows are printed so a regression can be
# attributed to the firmware, loader/kernel or userspace interval.
#
# Usage: sh tests/boot/x86-boot-time/run.sh
#        RUNS=5 sh tests/boot/x86-boot-time/run.sh
#
# Exit: 0 every run passed; 1 a run failed a budget; 2 a build or host precondition failed.

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/../../.." && pwd -P)
cd "$root"

runs=${RUNS:-2}
timeout_s=${TIMEOUT_S:-90}
case "$runs" in ''|*[!0-9]*) printf 'x86-boot-time: invalid RUNS=%s\n' "$runs" >&2; exit 2 ;; esac
case "$timeout_s" in ''|*[!0-9]*) printf 'x86-boot-time: invalid TIMEOUT_S=%s\n' "$timeout_s" >&2; exit 2 ;; esac
[ "$runs" -ge 1 ] || { printf 'x86-boot-time: RUNS must be at least 1\n' >&2; exit 2; }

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

evidence=${RAVEN_EVIDENCE_DIR:-}
if [ -z "$evidence" ]; then
    prjmgmt=$(find_prjmgmt "$here" || find_prjmgmt "$root") ||
        { printf 'x86-boot-time: cannot locate ravenbsd-prjmgmt\n' >&2; exit 2; }
    evidence=$prjmgmt/tickets/evidence/artifacts/S805/x86-boot-time
fi
mkdir -p "$evidence"

measure=$root/tests/boot/0.1.0-gate/measure.py
[ -r "$measure" ] || { printf 'x86-boot-time: measurement helper missing: %s\n' "$measure" >&2; exit 2; }

code=${RAVEN_OVMF_CODE:-/usr/share/OVMF/OVMF_CODE_4M.fd}
vars=${RAVEN_OVMF_VARS:-/usr/share/OVMF/OVMF_VARS_4M.fd}
[ -r "$code" ] || { printf 'x86-boot-time: OVMF code missing: %s\n' "$code" >&2; exit 2; }
[ -r "$vars" ] || { printf 'x86-boot-time: OVMF vars missing: %s\n' "$vars" >&2; exit 2; }
[ -r /dev/kvm ] || { printf 'x86-boot-time: /dev/kvm is not readable\n' >&2; exit 2; }

[ -z "$(git status --porcelain)" ] ||
    { printf 'x86-boot-time: worktree is dirty; the measurement must bind HEAD\n' >&2; exit 2; }
commit=$(git rev-parse --short HEAD)

image=$root/build/boot-gate/x86_64-release.img
mkdir -p "$(dirname "$image")"
if ! cargo xtask image --arch x86_64 --profile release --cmdline console=ttyS0 \
    --output "$image" >"$evidence/build.log" 2>&1; then
    printf 'x86-boot-time: release image build failed (see %s)\n' "$evidence/build.log" >&2
    exit 2
fi

printf 'load1=%s\n' "$(cut -d' ' -f1 /proc/loadavg)" >"$evidence/host.txt"
printf 'nproc=%s\n' "$(nproc)" >>"$evidence/host.txt"
qemu-system-x86_64 --version | head -n 1 >>"$evidence/host.txt"

failed=0
for accel in kvm tcg; do
    case "$accel" in
        kvm) accel_args="-enable-kvm -cpu host" ;;
        tcg) accel_args="-accel tcg -cpu qemu64,+rdrand" ;;
    esac
    out=$evidence/$accel
    mkdir -p "$out"
    run=1
    while [ "$run" -le "$runs" ]; do
        log=$out/run-$run.log
        vars_run=$out/vars-$run.fd
        cp "$vars" "$vars_run"
        run_load=$(cut -d' ' -f1 /proc/loadavg)
        run_freq=$(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq 2>/dev/null || echo 0)
        result=0
        output=$(timeout $((timeout_s + 15)) python3 "$measure" --log "$log" \
            --timeout "$timeout_s" -- \
            qemu-system-x86_64 -machine q35 -m 512M -smp 4 $accel_args \
            -serial @SERIAL@ -display none -monitor none -no-reboot \
            -drive "if=pflash,format=raw,readonly=on,file=$code" \
            -drive "if=pflash,format=raw,file=$vars_run" \
            -drive "format=raw,file=$image" \
            -nic none -netdev user,id=n0 -device virtio-net-pci,netdev=n0,disable-legacy=on) \
            || result=$?
        boot_ms=$(printf '%s\n' "$output" | sed -n 's/^boot_ms=//p')
        complete_ms=$(printf '%s\n' "$output" | sed -n 's/^complete_ms=//p')
        kernel_ms=$(printf '%s\n' "$output" | sed -n 's/^kernel_ms=//p')
        startup_ms=$(printf '%s\n' "$output" | sed -n 's/^startup_ms=//p')
        kernel_id=$(printf '%s\n' "$output" | sed -n 's/^kernel_id=//p')
        if [ "$result" -eq 0 ] && [ "$kernel_id" != "$commit" ]; then
            printf 'x86-boot-time: %s run %s kernel id %s does not match HEAD %s\n' \
                "$accel" "$run" "$kernel_id" "$commit" >&2
            result=1
        fi
        if [ "$result" -ne 0 ]; then
            printf 'x86-boot-time: %s run %s FAILED exit %s load1=%s cpu0_khz=%s\n' \
                "$accel" "$run" "$result" "$run_load" "$run_freq" >&2
            [ -z "$output" ] || printf '%s\n' "$output" >&2
            failed=$((failed + 1))
        else
            printf 'x86-boot-time: %s run=%s boot_ms=%s kernel_ms=%s startup_ms=%s complete_ms=%s load1=%s cpu0_khz=%s\n' \
                "$accel" "$run" "$boot_ms" "$kernel_ms" "$startup_ms" "$complete_ms" "$run_load" "$run_freq"
            case "$boot_ms" in ''|*[!0-9]*) printf 'x86-boot-time: %s run %s has no boot_ms\n' "$accel" "$run" >&2; failed=$((failed + 1)) ;; esac
            case "$complete_ms" in ''|*[!0-9]*) printf 'x86-boot-time: %s run %s has no complete_ms\n' "$accel" "$run" >&2; failed=$((failed + 1)) ;; esac
            case "$kernel_ms" in ''|*[!0-9]*) printf 'x86-boot-time: %s run %s has no kernel_ms\n' "$accel" "$run" >&2; failed=$((failed + 1)) ;; esac
            if [ "$kernel_ms" -ge 1000 ]; then
                printf 'x86-boot-time: %s run %s kernel %s ms >= 1000 ms\n' "$accel" "$run" "$kernel_ms" >&2
                failed=$((failed + 1))
            fi
            if [ "$boot_ms" -ge 5000 ]; then
                printf 'x86-boot-time: %s run %s boot %s ms >= 5000 ms\n' "$accel" "$run" "$boot_ms" >&2
                failed=$((failed + 1))
            fi
            if [ "$complete_ms" -ge 5000 ]; then
                printf 'x86-boot-time: %s run %s complete %s ms >= 5000 ms\n' "$accel" "$run" "$complete_ms" >&2
                failed=$((failed + 1))
            fi
        fi
        run=$((run + 1))
    done
done

if [ "$failed" -ne 0 ]; then
    printf 'x86-boot-time: FAILED: %s budget or run failure(s) (evidence %s)\n' "$failed" "$evidence" >&2
    exit 1
fi
printf 'x86-boot-time: PASSED: %s run(s) per accelerator under budget (commit %s)\n' "$runs" "$commit"
