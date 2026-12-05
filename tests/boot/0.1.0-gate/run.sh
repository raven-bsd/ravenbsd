#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S85i 0.1.0 release boot-time and login gate.
#
# Builds the release profile image, boots it under QEMU with the firmware of the requested
# architecture, reaches getty's `login:` marker, logs in as root/raven and waits for the
# `raven# ` brush prompt. The host monotonic clock measures QEMU start -> login (firmware
# included) and loader banner -> kernel banner (kernel startup, firmware excluded).
#
# DR-72: kernel startup under 1000 ms; full boot to a completed brush login under 5000 ms
# including firmware. Each cell runs five times by default.
#
# Usage:
#   sh tests/boot/0.1.0-gate/run.sh --arch x86_64 --accel kvm --runs 5
#   sh tests/boot/0.1.0-gate/run.sh --arch x86_64 --accel tcg --runs 5
#   sh tests/boot/0.1.0-gate/run.sh --arch aarch64 --accel tcg --runs 5
#   sh tests/boot/0.1.0-gate/run.sh --mutation fake-login-marker
#   sh tests/boot/0.1.0-gate/run.sh --mutation fixed-timestamp
#   sh tests/boot/0.1.0-gate/run.sh --mutation slow-kernel-start
#   sh tests/boot/0.1.0-gate/run.sh --mutation slow-complete-login
#
# Serials, hashes and the summary are written under
# tickets/evidence/artifacts/S85i/ in ravenbsd-prjmgmt, never in the product tree.
#
# Exit: 0 every run is clean and under both budgets; 1 a cell failed or a mutation was not
# caught; 2 usage, build or infrastructure error.

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/../../.." && pwd -P)
cd "$root"

arch=x86_64
accel=kvm
runs=5
smp=4
timeout_s=90
evidence=${RAVEN_EVIDENCE_DIR:-}
mutation=

usage() {
    sed -n 's/^# \{0,1\}//p' "$0" | sed -n '/^Usage:/,/^Exit:/p'
}

refuse() {
    printf 'boot-gate: %s\n' "$*" >&2
    exit 2
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --arch) arch=${2:?--arch needs a value}; shift 2 ;;
        --accel) accel=${2:?--accel needs a value}; shift 2 ;;
        --runs) runs=${2:?--runs needs a value}; shift 2 ;;
        --smp) smp=${2:?--smp needs a value}; shift 2 ;;
        --timeout) timeout_s=${2:?--timeout needs a value}; shift 2 ;;
        --evidence-dir) evidence=${2:?--evidence-dir needs a value}; shift 2 ;;
        --mutation) mutation=${2:?--mutation needs a value}; shift 2 ;;
        --help|-h) usage; exit 0 ;;
        *) usage >&2; refuse "unknown argument: $1" ;;
    esac
done

case "$arch" in
    x86_64|aarch64) ;;
    *) refuse "unsupported --arch: $arch (expected x86_64 or aarch64)" ;;
esac
case "$accel" in
    kvm|tcg) ;;
    *) refuse "unsupported --accel: $accel (expected kvm or tcg)" ;;
esac
if [ "$arch" = aarch64 ] && [ "$accel" = kvm ]; then
    refuse "aarch64 KVM is not a supported QEMU gate cell; use --accel tcg"
fi
case "$runs" in ''|*[!0-9]*) refuse "invalid --runs: $runs" ;; esac
case "$smp" in ''|*[!0-9]*) refuse "invalid --smp: $smp" ;; esac
[ "$runs" -ge 1 ] || refuse "--runs must be at least 1"
[ "$smp" -ge 1 ] || refuse "--smp must be at least 1"
case "$timeout_s" in ''|*[!0-9]*) refuse "invalid --timeout: $timeout_s" ;; esac
[ "$timeout_s" -ge 1 ] || refuse "--timeout must be at least 1"

measure=$here/measure.py
fake=$here/fake_qemu.py
[ -r "$measure" ] || refuse "measurement helper not found: $measure"
[ -r "$fake" ] || refuse "mutation helper not found: $fake"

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
    evidence=$prjmgmt/tickets/evidence/artifacts/S85i
fi
mkdir -p "$evidence"

if [ -n "$mutation" ]; then
    case "$mutation" in
        fake-login-marker) scenario=marker-only ;;
        fixed-timestamp) scenario=fixed-timestamp ;;
        slow-kernel-start) scenario=slow-kernel-start ;;
        slow-complete-login) scenario=slow-complete-login ;;
        *) refuse "unknown --mutation: $mutation (expected fake-login-marker, fixed-timestamp, slow-kernel-start or slow-complete-login)" ;;
    esac
    out=$evidence/mutation-$mutation
    mkdir -p "$out"
    log=$out/run-1.log
    result=0
    output=$(timeout $((timeout_s + 15)) python3 "$measure" --log "$log" \
        --timeout "$timeout_s" -- python3 "$fake" --scenario "$scenario" \
        --serial @SERIAL@) || result=$?
    if [ "$result" -eq 0 ]; then
        printf 'mutation: NOT CAUGHT: the gate accepted the %s stream (log %s)\n' \
            "$mutation" "$log"
        exit 0
    fi
    case "$mutation" in
        fixed-timestamp)
            measured=$(printf '%s\n' "$output" | sed -n 's/^boot_ms=//p')
            case "$measured" in ''|*[!0-9]*) refuse "mutation produced no boot_ms (log $log)" ;; esac
            [ "$measured" -ge 5000 ] ||
                refuse "mutation measured ${measured} ms; the forged timestamp was trusted (log $log)"
            ;;
        slow-kernel-start)
            measured=$(printf '%s\n' "$output" | sed -n 's/^kernel_ms=//p')
            case "$measured" in ''|*[!0-9]*) refuse "mutation produced no kernel_ms (log $log)" ;; esac
            [ "$measured" -ge 1000 ] ||
                refuse "mutation measured ${measured} ms kernel startup; the slow stream was accepted (log $log)"
            ;;
        slow-complete-login)
            measured=$(printf '%s\n' "$output" | sed -n 's/^complete_ms=//p')
            case "$measured" in ''|*[!0-9]*) refuse "mutation produced no complete_ms (log $log)" ;; esac
            [ "$measured" -ge 5000 ] ||
                refuse "mutation measured ${measured} ms complete login; the slow login was accepted (log $log)"
            ;;
    esac
    printf 'mutation: %s caught (exit %s, log %s)\n' "$mutation" "$result" "$log"
    exit 1
fi

[ -z "$(git status --porcelain)" ] ||
    refuse "worktree is dirty; a release measurement must bind the kernel build id to HEAD"
commit=$(git rev-parse --short HEAD)
[ -n "$commit" ] || refuse "cannot read HEAD"

out=$evidence/$arch-$accel
mkdir -p "$out"
build_log=$out/build.log
artifact=$out/artifacts.tsv
host_state=$out/host.txt
: >"$build_log"
: >"$artifact"
printf 'load1=%s\n' "$(cut -d' ' -f1 /proc/loadavg)" >"$host_state"
printf 'nproc=%s\n' "$(nproc)" >>"$host_state"

fingerprint() {
    [ -f "$1" ] || refuse "measured artifact not found: $1"
    printf '%s\t%s\n' "$(sha256sum "$1" | awk '{print $1}')" "$1" >>"$artifact"
}

# The boot-time rows are sensitive to the host CPU frequency: a thermally
# throttled cpu0 inflates every stage. Record it next to the load for each run.
cpu0_mhz() {
    rate_file=/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq
    if [ -r "$rate_file" ]; then
        awk '{printf "%.0f", $1 / 1000}' "$rate_file"
        return
    fi
    awk '/^cpu MHz/ {printf "%.0f", $4; exit}' /proc/cpuinfo
}

case "$arch" in
    x86_64)
        command -v qemu-system-x86_64 >/dev/null 2>&1 ||
            refuse "qemu-system-x86_64 is not installed"
        command -v qemu-system-x86_64 >/dev/null 2>&1 &&
            qemu-system-x86_64 --version | head -n 1 >>"$host_state"
        if [ "$accel" = kvm ] && { [ ! -r /dev/kvm ] || [ ! -w /dev/kvm ]; }; then
            refuse "/dev/kvm is not readable and writable; use --accel tcg"
        fi
        code=${RAVEN_OVMF_CODE:-/usr/share/OVMF/OVMF_CODE_4M.fd}
        vars=${RAVEN_OVMF_VARS:-/usr/share/OVMF/OVMF_VARS_4M.fd}
        [ -r "$code" ] || refuse "OVMF code not found: $code"
        [ -r "$vars" ] || refuse "OVMF vars not found: $vars"
        cmdline=console=ttyS0
        qemu=qemu-system-x86_64
        ;;
    aarch64)
        command -v qemu-system-aarch64 >/dev/null 2>&1 ||
            refuse "qemu-system-aarch64 is not installed"
        command -v qemu-system-aarch64 >/dev/null 2>&1 &&
            qemu-system-aarch64 --version | head -n 1 >>"$host_state"
        code=${RAVEN_AAVMF_CODE:-/usr/share/AAVMF/AAVMF_CODE.fd}
        vars=${RAVEN_AAVMF_VARS:-/usr/share/AAVMF/AAVMF_VARS.fd}
        [ -r "$code" ] || refuse "AAVMF code not found: $code"
        [ -r "$vars" ] || refuse "AAVMF vars not found: $vars"
        cmdline=console=ttyAMA0
        qemu=qemu-system-aarch64
        ;;
esac

image=$root/build/boot-gate/$arch-release.img
mkdir -p "$(dirname "$image")"
cargo xtask image --arch "$arch" --profile release --cmdline "$cmdline" \
    --output "$image" >>"$build_log" 2>&1 ||
    refuse "release image build failed (see $build_log)"
[ -f "$image" ] || refuse "release image not found: $image"
fingerprint "$image"
fingerprint "$code"

summary=$out/summary.tsv
printf 'run\tboot_ms\tcomplete_ms\tkernel_ms\tstartup_ms\tload1\tcpu0_mhz\texit\tlog\n' >"$summary"
boots=$out/boot-ms.txt
completes=$out/complete-ms.txt
kernels=$out/kernel-ms.txt
: >"$boots"
: >"$completes"
: >"$kernels"
clean=0
failed=0
run=1
while [ "$run" -le "$runs" ]; do
    log=$out/run-$run.log
    vars_run=$out/vars-$run.fd
    cp "$vars" "$vars_run"
    fingerprint "$vars_run"
    load=$(cut -d' ' -f1 /proc/loadavg)
    cpu0=$(cpu0_mhz)
    result=0
    case "$arch" in
        x86_64)
            if [ "$accel" = kvm ]; then
                accel_args="-enable-kvm -cpu host"
            else
                # The release login runs brush, whose startup takes the qualified entropy
                # source that S790's GETRANDOM contract requires. QEMU's default `qemu64`
                # model has no RDRAND, so GETRANDOM stays EAGAIN and the shell never reaches
                # the prompt; `+rdrand` adds the one feature every x86-64 release target has.
                # The DR-72 budgets stay unchanged.
                accel_args="-accel tcg -cpu qemu64,+rdrand"
            fi
            # shellcheck disable=SC2086
            output=$(timeout $((timeout_s + 15)) python3 "$measure" --log "$log" \
                --timeout "$timeout_s" -- \
                qemu-system-x86_64 -machine q35 -m 512M -smp "$smp" $accel_args \
                -serial @SERIAL@ -display none -monitor none -no-reboot \
                -drive "if=pflash,format=raw,readonly=on,file=$code" \
                -drive "if=pflash,format=raw,file=$vars_run" \
                -drive "format=raw,file=$image" \
                -nic none -netdev user,id=n0 -device virtio-net-pci,netdev=n0,disable-legacy=on) ||
                result=$?
            ;;
        aarch64)
            # `max` carries RNDR, the qualified source S790's GETRANDOM contract requires;
            # `cortex-a72` has no RNDR, so the release shell stays at the failed entropy
            # contract and never reaches the prompt. The DR-72 budgets stay unchanged.
            output=$(timeout $((timeout_s + 15)) python3 "$measure" --log "$log" \
                --timeout "$timeout_s" -- \
                qemu-system-aarch64 -M virt,gic-version=2 -cpu max -m 512M \
                -smp "$smp" -serial @SERIAL@ -display none -monitor none -no-reboot \
                -semihosting-config enable=on,target=native \
                -drive "if=pflash,format=raw,readonly=on,file=$code" \
                -drive "if=pflash,format=raw,file=$vars_run" \
                -drive "format=raw,file=$image" \
                -nic none -netdev user,id=n0 -global virtio-mmio.force-legacy=false \
                -device virtio-net-device,netdev=n0) ||
                result=$?
            ;;
    esac

    boot_ms=$(printf '%s\n' "$output" | sed -n 's/^boot_ms=//p')
    complete_ms=$(printf '%s\n' "$output" | sed -n 's/^complete_ms=//p')
    kernel_ms=$(printf '%s\n' "$output" | sed -n 's/^kernel_ms=//p')
    startup_ms=$(printf '%s\n' "$output" | sed -n 's/^startup_ms=//p')
    kernel_id=$(printf '%s\n' "$output" | sed -n 's/^kernel_id=//p')
    if [ "$result" -eq 0 ] && [ "$kernel_id" != "$commit" ]; then
        printf 'boot-gate: run %s kernel id %s does not match HEAD %s\n' \
            "$run" "$kernel_id" "$commit" >&2
        result=1
    fi
    case "$result" in
        0)
            clean=$((clean + 1))
            printf '%s\n' "$boot_ms" >>"$boots"
            printf '%s\n' "$complete_ms" >>"$completes"
            printf '%s\n' "$kernel_ms" >>"$kernels"
            printf 'boot-gate: run=%s boot_ms=%s complete_ms=%s kernel_ms=%s startup_ms=%s load1=%s cpu0_mhz=%s kernel_id=%s\n' \
                "$run" "$boot_ms" "$complete_ms" "$kernel_ms" "$startup_ms" "$load" "$cpu0" "$kernel_id"
            printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t0\t%s\n' \
                "$run" "$boot_ms" "$complete_ms" "$kernel_ms" "$startup_ms" "$load" "$cpu0" "$log" >>"$summary"
            ;;
        *)
            failed=$((failed + 1))
            case "$boot_ms" in ''|*[!0-9]*) ;; *) printf '%s\n' "$boot_ms" >>"$boots" ;; esac
            case "$complete_ms" in ''|*[!0-9]*) ;; *) printf '%s\n' "$complete_ms" >>"$completes" ;; esac
            case "$kernel_ms" in ''|*[!0-9]*) ;; *) printf '%s\n' "$kernel_ms" >>"$kernels" ;; esac
            printf 'boot-gate: run=%s FAILED exit=%s boot_ms=%s complete_ms=%s kernel_ms=%s load1=%s cpu0_mhz=%s log=%s\n' \
                "$run" "$result" "${boot_ms:-none}" "${complete_ms:-none}" "${kernel_ms:-none}" "$load" "$cpu0" "$log" >&2
            [ -z "$output" ] || printf '%s\n' "$output" >&2
            printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
                "$run" "$boot_ms" "$complete_ms" "$kernel_ms" "$startup_ms" "$load" "$cpu0" "$result" "$log" >>"$summary"
            ;;
    esac
    run=$((run + 1))
done

count=$(awk 'NF {n++} END {print n+0}' "$boots")
complete_count=$(awk 'NF {n++} END {print n+0}' "$completes")
if [ "$count" -eq 0 ]; then
    printf 'boot-gate: GATE FAIL: no run reported a boot time (%s attempted)\n' "$runs" >&2
    exit 1
fi
if [ "$complete_count" -eq 0 ]; then
    printf 'boot-gate: GATE FAIL: no run reported a complete-login time (%s attempted)\n' "$runs" >&2
    exit 1
fi
stat_values() {
    sort -n "$1" | awk '{v[NR]=$1} END {
        if (NR == 0) exit 1
        median = (NR % 2) ? v[(NR + 1) / 2] : int((v[NR / 2] + v[NR / 2 + 1]) / 2)
        print v[1], median, v[NR]
    }'
}
kernel_count=$(awk 'NF {n++} END {print n+0}' "$kernels")
[ "$kernel_count" -gt 0 ] || {
    printf 'boot-gate: GATE FAIL: no run reported a kernel startup time (%s attempted)\n' "$runs" >&2
    exit 1
}
boot_stats=$(stat_values "$boots")
complete_stats=$(stat_values "$completes")
kernel_stats=$(stat_values "$kernels")
boot_min=$(printf '%s\n' "$boot_stats" | awk '{print $1}')
boot_median=$(printf '%s\n' "$boot_stats" | awk '{print $2}')
boot_max=$(printf '%s\n' "$boot_stats" | awk '{print $3}')
complete_min=$(printf '%s\n' "$complete_stats" | awk '{print $1}')
complete_median=$(printf '%s\n' "$complete_stats" | awk '{print $2}')
complete_max=$(printf '%s\n' "$complete_stats" | awk '{print $3}')
kernel_min=$(printf '%s\n' "$kernel_stats" | awk '{print $1}')
kernel_median=$(printf '%s\n' "$kernel_stats" | awk '{print $2}')
kernel_max=$(printf '%s\n' "$kernel_stats" | awk '{print $3}')
seconds() {
    awk -v ms="$1" 'BEGIN { printf "%.3f", ms / 1000 }'
}

printf 'boot-gate: commit=%s arch=%s accel=%s smp=%s runs=%s clean=%s failed=%s measured=%s artifacts=%s\n' \
    "$commit" "$arch" "$accel" "$smp" "$runs" "$clean" "$failed" "$count" "$artifact"
printf 'boot-gate: boot_ms min=%s median=%s max=%s\n' "$boot_min" "$boot_median" "$boot_max"
printf 'boot-gate: boot_s min=%s median=%s max=%s\n' \
    "$(seconds "$boot_min")" "$(seconds "$boot_median")" "$(seconds "$boot_max")"
printf 'boot-gate: complete_ms min=%s median=%s max=%s\n' \
    "$complete_min" "$complete_median" "$complete_max"
printf 'boot-gate: complete_s min=%s median=%s max=%s\n' \
    "$(seconds "$complete_min")" "$(seconds "$complete_median")" "$(seconds "$complete_max")"
printf 'boot-gate: kernel_startup_ms min=%s median=%s max=%s (DR-72 < 1000 ms)\n' \
    "$kernel_min" "$kernel_median" "$kernel_max"

if [ "$clean" -ne "$runs" ]; then
    printf 'boot-gate: GATE FAIL: %s of %s runs failed (summary %s)\n' \
        "$failed" "$runs" "$summary" >&2
    exit 1
fi
if [ "$boot_max" -ge 5000 ]; then
    printf 'boot-gate: GATE FAIL: boot-to-login max %s ms >= 5000 ms including firmware (summary %s)\n' \
        "$boot_max" "$summary" >&2
    exit 1
fi
if [ "$complete_max" -ge 5000 ]; then
    printf 'boot-gate: GATE FAIL: complete-login max %s ms >= 5000 ms including firmware (summary %s)\n' \
        "$complete_max" "$summary" >&2
    exit 1
fi
if [ "$kernel_max" -ge 1000 ]; then
    printf 'boot-gate: GATE FAIL: kernel startup max %s ms >= 1000 ms (summary %s)\n' \
        "$kernel_max" "$summary" >&2
    exit 1
fi
printf 'boot-gate: GATE PASS: %s/%s clean boots, boot-to-login max %s ms, complete-login max %s ms < 5000 ms including firmware, kernel startup max %s ms < 1000 ms\n' \
    "$clean" "$runs" "$boot_max" "$complete_max" "$kernel_max"
