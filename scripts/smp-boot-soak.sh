#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S107 KVM/TCG release-image boot-loop soak.
#
# Each boot is a foreground QEMU process. Its serial output is tee'd to a raw log and a
# timestamped log; the runner requires `sched: user SMP on`, `smp: N cpus online` and a
# `login:` prompt, preserves every log, and stops on the first failure without retrying.
# The soak passes no boot flags, so `sched: user SMP on` is the shipped-default contract.
# The timestamp of the first login line gives boot-to-login; the per-mode p50/p90 are
# written to summary.txt.
#
# S861 adds the aarch64 TCG path: `--arch aarch64` builds the aarch64 release image and boots it
# under AAVMF/virt TCG with -smp 1/2/4. The aarch64 rows additionally require the brush prompt and
# record complete_ms and the AAVMF floor (loader_ms) from the S806 aarch64 boot-time driver. The
# x86_64 default, including the KVM rows, is unchanged.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd -P)
cd "$root"

arch=x86_64
image=
profile=release
kvm4=50
kvm2=20
kvm1=20
tcg1=0
tcg2=0
tcg4=10
kvm_set=0
tcg_set=0
check=0
kvm_timeout=15
tcg_timeout=30
force_build=0
wait_idle=0
allow_jobs=0
allow_qemu=0
default_max_load() {
    n=$(nproc 2>/dev/null || echo 4)
    case "$n" in ''|*[!0-9]*) n=4 ;; esac
    m=$((n / 4))
    [ "$m" -lt 2 ] && m=2
    echo "$m"
}
max_load=$(default_max_load)
out_root=build/smp-boot-soak

# Per-boot host telemetry (S107 rev 49). A sample is best-effort and never changes a boot's
# pass/fail, timeout or login detection. `jobs` is the live xtask/cargo/rustc/clippy/rustdoc
# class; zombie, dead, stopped and traced processes are ignored, matching the preflight.
host_sample() {
    load1=$(cut -d' ' -f1 /proc/loadavg 2>/dev/null || echo 0)
    counts=$(ps -eo stat=,comm= 2>/dev/null | awk '
        $1 !~ /^[ZXTt]/ {
            if ($2 ~ /^qemu-system-/) q++
            else if ($2 ~ /^(xtask|cargo|rustc|clippy-driver|rustdoc)$/) j++
        }
        END { printf "%d %d", q+0, j+0 }')
    printf '%s %s\n' "$load1" "$counts"
}

record_host_row() {
    # mode run start end before after status login_s
    _mode=$1; _run=$2; _start=$3; _end=$4; _before=$5; _after=$6; _status=$7; _login=${8:-}
    _lb=${_before%% *}; _rest=${_before#* }; _qb=${_rest%% *}; _jb=${_rest#* }
    _la=${_after%% *}; _rest=${_after#* }; _qa=${_rest%% *}; _ja=${_rest#* }
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$_mode" "$_run" "$_start" "$_end" "$_lb" "$_qb" "$_jb" "$_la" "$_qa" "$_ja" "$_status" "$_login" \
        >> "$host_tsv" 2>/dev/null || true
}

print_host_summary() {
    [ -f "$host_tsv" ] || return 0
    _rows=$(awk 'END { print NR }' "$host_tsv" 2>/dev/null || echo 1)
    case "$_rows" in ''|*[!0-9]*) _rows=1 ;; esac
    _rows=$((_rows - 1))
    [ "$_rows" -lt 0 ] && _rows=0
    _tab=$(printf '\t')
    awk -F "$_tab" -v rows="$_rows" -v file="$host_tsv" '
        NR > 1 {
            if ($5+0 > lb) lb=$5+0; if ($8+0 > la) la=$8+0;
            if ($6+0 > qb) qb=$6+0; if ($9+0 > qa) qa=$9+0;
            if ($7+0 > jb) jb=$7+0; if ($10+0 > ja) ja=$10+0;
        }
        END {
            printf "smp-boot-soak: host telemetry boots=%d max_load1_before=%d max_load1_after=%d max_qemu_before=%d max_qemu_after=%d max_jobs_before=%d max_jobs_after=%d file=%s\n", rows, lb, la, qb, qa, jb, ja, file
        }' "$host_tsv" 2>/dev/null || echo "smp-boot-soak: host telemetry boots=$_rows file=$host_tsv"
}

usage() {
    cat <<'EOF'
usage: sh scripts/smp-boot-soak.sh [options]

  --arch A         x86_64 (default) or aarch64; aarch64 is TCG-only under AAVMF
  --kvm4 N         number of KVM -smp 4 boots (default 50)
  --kvm2 N         number of KVM -smp 2 boots (default 20)
  --kvm1 N         number of KVM -smp 1 boots (default 20)
  --tcg1 N         number of TCG -smp 1 boots (default 0 for x86_64, 10 for aarch64)
  --tcg2 N         number of TCG -smp 2 boots (default 0 for x86_64, 10 for aarch64)
  --tcg4 N         number of TCG -smp 4 boots (default 10)
  --timeout-kvm S  per-boot KVM timeout (default 15)
  --timeout-tcg S  per-boot TCG timeout (default 30)
  --image PATH     release image (default build/<arch>/ravenbsd-<arch>.img)
  --build          force a release image build (needs a clean tree)
  --out DIR        log root (default build/smp-boot-soak/<utc>)
  --wait-for-idle S wait up to S seconds for no other QEMU/xtask/cargo/rustc and load <= 2.0
  --allow-jobs     ignore co-tenant cargo/rustc/xtask builds (functional boot rows)
  --allow-qemu N   tolerate up to N other QEMU processes (functional rows; default 0)
  --max-load L     maximum 1-minute load average for the preflight (default max(2, nproc/4))
  --check          validate the host tools/firmware and run the injected-stall selftest
  -h, --help       show this help

The release image is built only when missing or --build is given. Every boot is foreground;
a missing `sched: user SMP on`, `smp: N cpus online` or `login:` line is a failure. An aarch64
boot additionally needs the brush prompt and complete_ms under the DR-78 10 s preliminary bound.
The preflight refuses a busy host by default; use --wait-for-idle on a shared machine. KVM
aarch64 is not available on this host; --arch aarch64 is TCG-only.
EOF
}

# The single login/SMP/panic predicate used by every boot and by `--check`. It prints the failed
# check so a red run names the missing contract instead of only the log path.
verify_log() {
    _raw=$1
    _smp=$2
    grep -q "smp: $_smp cpus online" "$_raw" || { echo "no 'smp: $_smp cpus online'"; return 1; }
    grep -q 'sched: user SMP on' "$_raw" || { echo "no 'sched: user SMP on'"; return 1; }
    grep -q 'login:' "$_raw" || { echo "no login prompt"; return 1; }
    if grep -qiE 'CPU Reset|triple fault|KERNEL PANIC' "$_raw"; then
        echo "reset/panic marker"
        return 1
    fi
    return 0
}

# Host/firmware validation plus the injected-stall proof. A stalling serial stream must fail the
# same login predicate the soak uses; a wrong image must not reach the loader. No real boot is
# claimed by this path.
run_check() {
    command -v python3 >/dev/null 2>&1 || { echo "smp-boot-soak: check: python3 not found" >&2; return 2; }
    command -v "$qemu" >/dev/null 2>&1 || { echo "smp-boot-soak: check: $qemu not found" >&2; return 2; }
    [ -r "$code" ] || { echo "smp-boot-soak: check: firmware code not readable: $code" >&2; return 2; }
    [ -r "$vars" ] || { echo "smp-boot-soak: check: firmware vars not readable: $vars" >&2; return 2; }
    _tmp=$(mktemp -d "${TMPDIR:-/tmp}/smp-boot-soak-check.XXXXXX")
    trap 'rm -rf "$_tmp"' EXIT

    printf 'smp: 1 cpus online\nsched: user SMP on\nlogin: \n' > "$_tmp/good.log"
    printf 'smp: 1 cpus online\nsched: user SMP on\n' > "$_tmp/stall.log"
    verify_log "$_tmp/good.log" 1 >/dev/null || {
        echo "smp-boot-soak: check: login predicate rejected a complete log" >&2; return 1; }
    if verify_log "$_tmp/stall.log" 1 >/dev/null; then
        echo "smp-boot-soak: check: login predicate accepted a stalled log" >&2
        return 1
    fi

    if [ "$arch" = aarch64 ]; then
        if timeout 20 python3 "$measure" --log "$_tmp/stall-aarch64.log" \
            --lines "$_tmp/stall-aarch64.lines" --timeout 2 -- \
            python3 "$stall_qemu" -serial @SERIAL@ -display none >/dev/null \
            2>"$_tmp/stall-aarch64.err"; then
            echo "smp-boot-soak: check: injected aarch64 stall passed the driver" >&2
            return 1
        fi
        grep -q 'loader: RavenBSD loader 0.1' "$_tmp/stall-aarch64.log" || {
            echo "smp-boot-soak: check: injected stall never reached the loader banner" >&2; return 1; }
        grep -q 'login:' "$_tmp/stall-aarch64.log" || {
            echo "smp-boot-soak: check: injected stall never reached the login prompt" >&2; return 1; }

        head -c 1048576 /dev/zero > "$_tmp/wrong.img"
        cp "$vars" "$_tmp/wrong-vars.fd"
        if timeout 30 python3 "$measure" --log "$_tmp/wrong.log" \
            --lines "$_tmp/wrong.lines" --timeout 8 -- \
            "$qemu" -M virt,gic-version=2 -cpu max -m 512M -smp 1 -serial @SERIAL@ \
                -display none -monitor none -no-reboot \
                -drive "if=pflash,format=raw,readonly=on,file=$code" \
                -drive "if=pflash,format=raw,file=$_tmp/wrong-vars.fd" \
                -drive "format=raw,file=$_tmp/wrong.img" >/dev/null 2>"$_tmp/wrong.err"; then
            echo "smp-boot-soak: check: wrong-image negative case reached the brush prompt" >&2
            return 1
        fi
        echo "smp-boot-soak: check PASS (aarch64 tools/firmware; injected stall and wrong image rejected)"
    else
        if timeout 10 python3 "$x86_driver" --timeout 1 --raw "$_tmp/x86-stall.log" \
            --stamped "$_tmp/x86-stall.stamped" -- sh -c 'sleep 5' >/dev/null 2>&1; then
            echo "smp-boot-soak: check: injected x86 stall passed the driver" >&2
            return 1
        fi
        echo "smp-boot-soak: check PASS (x86_64 tools/firmware; injected stall rejected)"
    fi
    return 0
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --arch) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; arch=$2; shift 2 ;;
        --kvm4) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; kvm4=$2; kvm_set=1; shift 2 ;;
        --kvm2) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; kvm2=$2; kvm_set=1; shift 2 ;;
        --kvm1) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; kvm1=$2; kvm_set=1; shift 2 ;;
        --tcg1) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; tcg1=$2; tcg_set=1; shift 2 ;;
        --tcg2) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; tcg2=$2; tcg_set=1; shift 2 ;;
        --tcg4) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; tcg4=$2; tcg_set=1; shift 2 ;;
        --timeout-kvm) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; kvm_timeout=$2; shift 2 ;;
        --timeout-tcg) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; tcg_timeout=$2; shift 2 ;;
        --image) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; image=$2; shift 2 ;;
        --build) force_build=1; shift ;;
        --out) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; out_root=$2; shift 2 ;;
        --wait-for-idle) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; wait_idle=$2; shift 2 ;;
        --allow-jobs) allow_jobs=1; shift ;;
        --allow-qemu) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; allow_qemu=$2; shift 2 ;;
        --max-load) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; max_load=$2; shift 2 ;;
        --check) check=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "smp-boot-soak: unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done

case "$arch" in
    x86_64) ;;
    aarch64) ;;
    *) echo "smp-boot-soak: unknown --arch: $arch (expected x86_64 or aarch64)" >&2; exit 2 ;;
esac
for value in "$kvm4" "$kvm2" "$kvm1" "$tcg1" "$tcg2" "$tcg4" "$kvm_timeout" "$tcg_timeout"; do
    case "$value" in ''|*[!0-9]*) echo "smp-boot-soak: invalid count/timeout: $value" >&2; exit 2 ;; esac
done
if [ "$arch" = aarch64 ]; then
    if [ "$kvm_set" -eq 0 ]; then kvm4=0; kvm2=0; kvm1=0; fi
    if [ "$kvm4" -gt 0 ] || [ "$kvm2" -gt 0 ] || [ "$kvm1" -gt 0 ]; then
        echo "smp-boot-soak: KVM aarch64 is not available; --arch aarch64 is TCG-only" >&2
        exit 2
    fi
    if [ "$tcg_set" -eq 0 ]; then tcg1=10; tcg2=10; fi
fi

if [ -z "$image" ]; then
    image=build/$arch/ravenbsd-$arch.img
fi

case "$arch" in
    aarch64)
        qemu=qemu-system-aarch64
        code=${RAVEN_AAVMF_CODE:-/usr/share/AAVMF/AAVMF_CODE.fd}
        vars=${RAVEN_AAVMF_VARS:-/usr/share/AAVMF/AAVMF_VARS.fd}
        ;;
    *)
        qemu=qemu-system-x86_64
        code=${RAVEN_OVMF_CODE:-/usr/share/OVMF/OVMF_CODE_4M.fd}
        vars=${RAVEN_OVMF_VARS:-/usr/share/OVMF/OVMF_VARS_4M.fd}
        ;;
esac
measure=$root/tests/boot/aarch64-boot-time/measure.py
stall_qemu=$root/tests/boot/aarch64-boot-time/stall_qemu.py
x86_driver=$root/tests/smp/boot/soak_boot.py

if [ "$check" -eq 1 ]; then
    run_check
    exit 0
fi

stamp=$(date -u +%Y%m%dT%H%M%SZ)
out=$out_root/$stamp
mkdir -p "$out"
host_tsv=$out/host.tsv
printf 'mode\trun\tstart_utc\tend_utc\tload1_before\tqemu_before\tjobs_before\tload1_after\tqemu_after\tjobs_after\tstatus\tlogin_s\n' > "$host_tsv"
if [ "$arch" = aarch64 ]; then
    aarch64_tsv=$out/aarch64.tsv
    printf 'mode\trun\tload1\tloader_ms\tlogin_ms\tcomplete_ms\tstatus\n' > "$aarch64_tsv"
fi
trap print_host_summary EXIT

set -- \
    --context "smp-boot-soak" \
    --wait "$wait_idle" \
    --max-load "$max_load" \
    --allow-qemu "$allow_qemu" \
    --state-file "$out/host-state.txt"
if [ "$allow_jobs" -eq 1 ]; then
    set -- "$@" --allow-jobs
fi
sh tests/smp/boot/host-idle.sh "$@"

command -v "$qemu" >/dev/null 2>&1 || { echo "smp-boot-soak: $qemu not found" >&2; exit 2; }

if [ "$force_build" -eq 1 ] || [ ! -f "$image" ]; then
    if [ "$arch" = aarch64 ]; then
        cargo xtask image --arch aarch64 --profile "$profile" \
            --cmdline "console=ttyAMA0 loglevel=info" --output "$image"
    else
        cargo xtask image --arch x86_64 --profile "$profile"
    fi
fi
if [ ! -f "$image" ]; then
    echo "smp-boot-soak: image not found: $image" >&2
    exit 2
fi
if [ "$arch" = x86_64 ] && [ ! -w /dev/kvm ] \
    && { [ "$kvm4" -gt 0 ] || [ "$kvm2" -gt 0 ] || [ "$kvm1" -gt 0 ]; }; then
    echo "smp-boot-soak: BLOCKED: /dev/kvm is not readable/writable" >&2
    exit 2
fi

[ -f "$code" ] || { echo "smp-boot-soak: missing firmware code $code" >&2; exit 2; }
[ -f "$vars" ] || { echo "smp-boot-soak: missing firmware vars $vars" >&2; exit 2; }

echo "smp-boot-soak: image=$image commit=$(git rev-parse HEAD 2>/dev/null || echo unknown)"
echo "smp-boot-soak: logs=$out"
echo "smp-boot-soak: counts arch=$arch kvm4=$kvm4 kvm2=$kvm2 kvm1=$kvm1 tcg1=$tcg1 tcg2=$tcg2 tcg4=$tcg4"

run_one() {
    mode=$1
    smp=$2
    kvm=$3
    timeout_secs=$4
    count=$5
    logdir=$out/$mode
    mkdir -p "$logdir"
    durations=$logdir/durations.txt
    : > "$durations"
    if [ "$arch" = aarch64 ]; then
        loaders=$logdir/loader.txt
        : > "$loaders"
    fi

    i=1
    while [ "$i" -le "$count" ]; do
        raw=$logdir/run-$i.log
        work=$(mktemp -d "${TMPDIR:-/tmp}/smp-boot-soak.XXXXXX")
        cp "$vars" "$work/vars.fd"
        echo "smp-boot-soak: $mode run $i/$count smp=$smp timeout=${timeout_secs}s"
        host_start=$(date -u +%Y-%m-%dT%H:%M:%SZ)
        host_before=$(host_sample)
        if [ "$arch" = aarch64 ]; then
            # The S806 driver reads the serial socket, logs in and requires the brush prompt;
            # complete_ms and loader_ms are host-monotonic and include the AAVMF floor.
            lines=$logdir/run-$i.lines
            json=$logdir/run-$i.json
            boot_rc=0
            timeout $((timeout_secs + 15)) python3 "$measure" \
                --log "$raw" --lines "$lines" --timeout "$timeout_secs" -- \
                "$qemu" -M virt,gic-version=2 -cpu max -m 512M -smp "$smp" \
                    -serial @SERIAL@ -display none -monitor none -no-reboot \
                    -semihosting-config enable=on,target=native \
                    -drive "if=pflash,format=raw,readonly=on,file=$code" \
                    -drive "if=pflash,format=raw,file=$work/vars.fd" \
                    -drive "format=raw,file=$image" \
                    -nic none -netdev user,id=n0 \
                    -global virtio-mmio.force-legacy=false \
                    -device virtio-net-device,netdev=n0 >"$json" \
                    2>"$logdir/run-$i.measure.log" || boot_rc=$?
            host_end=$(date -u +%Y-%m-%dT%H:%M:%SZ)
            host_after=$(host_sample)
            rm -rf "$work"
            if [ "$boot_rc" -ne 0 ]; then
                record_host_row "$mode" "$i" "$host_start" "$host_end" "$host_before" "$host_after" fail ""
                echo "smp-boot-soak: FAIL $mode run $i: aarch64 driver exit $boot_rc" >&2
                echo "smp-boot-soak: log=$raw" >&2
                tail -n 40 "$raw" >&2 || true
                exit 1
            fi
            if ! reason=$(verify_log "$raw" "$smp"); then
                record_host_row "$mode" "$i" "$host_start" "$host_end" "$host_before" "$host_after" fail ""
                echo "smp-boot-soak: FAIL $mode run $i: $reason" >&2
                echo "smp-boot-soak: log=$raw" >&2
                tail -n 40 "$raw" >&2 || true
                exit 1
            fi
            loader_ms=$(sed -n 's/.*"loader_ms": \([0-9][0-9]*\).*/\1/p' "$json")
            login_ms=$(sed -n 's/.*"login_ms": \([0-9][0-9]*\).*/\1/p' "$json")
            complete_ms=$(sed -n 's/.*"complete_ms": \([0-9][0-9]*\).*/\1/p' "$json")
            case "$loader_ms$login_ms$complete_ms" in
                ''|*[!0-9]*)
                    record_host_row "$mode" "$i" "$host_start" "$host_end" "$host_before" "$host_after" fail ""
                    echo "smp-boot-soak: FAIL $mode run $i: incomplete aarch64 timing in $json" >&2
                    exit 1
                    ;;
            esac
            if [ "$complete_ms" -ge 10000 ]; then
                record_host_row "$mode" "$i" "$host_start" "$host_end" "$host_before" "$host_after" fail ""
                echo "smp-boot-soak: FAIL $mode run $i: complete_ms=$complete_ms >= 10000 (DR-78)" >&2
                echo "smp-boot-soak: log=$raw" >&2
                exit 1
            fi
            login_s=$(awk -v ms="$login_ms" 'BEGIN { printf "%.3f", ms / 1000 }')
            load1=$(cut -d' ' -f1 /proc/loadavg 2>/dev/null || echo 0)
            record_host_row "$mode" "$i" "$host_start" "$host_end" "$host_before" "$host_after" pass "$login_s"
            printf '%s\t%s\t%s\t%s\t%s\t%s\tpass\n' "$mode" "$i" "$load1" \
                "$loader_ms" "$login_ms" "$complete_ms" >> "$aarch64_tsv"
            printf '%s\n' "$complete_ms" >> "$durations"
            printf '%s\n' "$loader_ms" >> "$loaders"
            echo "smp-boot-soak: PASS $mode run $i loader_ms=$loader_ms login_ms=$login_ms complete_ms=$complete_ms"
        else
            stamped=$logdir/run-$i.stamped.log
            if [ "$kvm" -eq 1 ]; then
                accel='-enable-kvm -cpu host'
            else
                accel=
            fi
            # The helper is a foreground QEMU supervisor: it reads the serial pty, timestamps
            # lines, and terminates QEMU as soon as the login prompt arrives (or at the timeout).
            login_rc=0
            login_out=$(python3 "$x86_driver" \
                --timeout "$timeout_secs" --raw "$raw" --stamped "$stamped" -- \
                qemu-system-x86_64 \
                    -machine q35 -m 512M -smp "$smp" $accel \
                    -serial stdio -display none -monitor none -no-reboot \
                    -drive "if=pflash,format=raw,readonly=on,file=$code" \
                    -drive "if=pflash,format=raw,file=$work/vars.fd" \
                    -drive "format=raw,file=$image" \
                    -nic none -netdev user,id=n0 \
                    -device virtio-net-pci,netdev=n0,disable-legacy=on \
                    -device isa-debug-exit,iobase=0xf4,iosize=0x04) || login_rc=$?
            host_end=$(date -u +%Y-%m-%dT%H:%M:%SZ)
            host_after=$(host_sample)
            rm -rf "$work"
            # The helper looks for the prompt only in its incomplete line buffer, so a `login:`
            # that shares a read with later console output is missed. The preserved stamped log
            # still has the prompt and its real timestamp; that is the same boot, not a retry.
            if [ "$login_rc" -ne 0 ] && grep -q 'login:' "$raw"; then
                recovered=$(awk '/login:/ { print "login_s=" $1; exit }' "$stamped" 2>/dev/null || true)
                if [ -n "$recovered" ]; then
                    login_out=$recovered
                    login_rc=0
                fi
            fi
            if [ "$login_rc" -ne 0 ]; then
                record_host_row "$mode" "$i" "$host_start" "$host_end" "$host_before" "$host_after" fail ""
                echo "smp-boot-soak: FAIL $mode run $i: $login_out" >&2
                echo "smp-boot-soak: log=$raw" >&2
                tail -n 40 "$raw" >&2 || true
                exit 1
            fi
            if ! reason=$(verify_log "$raw" "$smp"); then
                record_host_row "$mode" "$i" "$host_start" "$host_end" "$host_before" "$host_after" fail ""
                echo "smp-boot-soak: FAIL $mode run $i: $reason" >&2
                echo "smp-boot-soak: log=$raw" >&2
                tail -n 40 "$raw" >&2
                exit 1
            fi

            elapsed=${login_out#login_s=}
            case $elapsed in
                ''|*[!0-9.]*)
                    record_host_row "$mode" "$i" "$host_start" "$host_end" "$host_before" "$host_after" fail ""
                    echo "smp-boot-soak: FAIL $mode run $i: bad timing '$login_out'" >&2
                    exit 1
                    ;;
            esac
            record_host_row "$mode" "$i" "$host_start" "$host_end" "$host_before" "$host_after" pass "$elapsed"
            printf '%s\n' "$elapsed" >> "$durations"
            echo "smp-boot-soak: PASS $mode run $i login_s=$elapsed"
        fi
        i=$((i + 1))
    done

    count_actual=$(wc -l < "$durations" | tr -d ' ')
    if [ "$count_actual" -eq 0 ]; then
        return 0
    fi
    sort -n "$durations" > "$logdir/durations.sorted"
    worst=$(tail -n 1 "$logdir/durations.sorted")
    p50_rank=$(awk -v n="$count_actual" 'BEGIN { print int((n * 50 + 99) / 100) }')
    p90_rank=$(awk -v n="$count_actual" 'BEGIN { print int((n * 90 + 99) / 100) }')
    p50=$(sed -n "${p50_rank}p" "$logdir/durations.sorted")
    p90=$(sed -n "${p90_rank}p" "$logdir/durations.sorted")
    if [ "$arch" = aarch64 ]; then
        sort -n "$loaders" > "$logdir/loader.sorted"
        loader_min=$(head -n 1 "$logdir/loader.sorted")
        loader_max=$(tail -n 1 "$logdir/loader.sorted")
        printf '%s runs=%s p50_complete_ms=%s p90_complete_ms=%s worst_complete_ms=%s loader_ms_min=%s loader_ms_max=%s\n' \
            "$mode" "$count_actual" "$p50" "$p90" "$worst" "$loader_min" "$loader_max" >> "$out/summary.txt"
        echo "smp-boot-soak: $mode runs=$count_actual p50_complete_ms=$p50 p90_complete_ms=$p90 worst_complete_ms=$worst loader_ms=$loader_min..$loader_max"
    else
        printf '%s runs=%s p50_s=%s p90_s=%s worst_s=%s\n' "$mode" "$count_actual" "$p50" "$p90" "$worst" >> "$out/summary.txt"
        echo "smp-boot-soak: $mode runs=$count_actual p50_s=$p50 p90_s=$p90 worst_s=$worst"
    fi
}

: > "$out/summary.txt"
if [ "$arch" = aarch64 ]; then
    if [ "$tcg1" -gt 0 ]; then run_one tcg1 1 0 "$tcg_timeout" "$tcg1"; fi
    if [ "$tcg2" -gt 0 ]; then run_one tcg2 2 0 "$tcg_timeout" "$tcg2"; fi
    if [ "$tcg4" -gt 0 ]; then run_one tcg4 4 0 "$tcg_timeout" "$tcg4"; fi
else
    if [ "$kvm1" -gt 0 ]; then run_one kvm1 1 1 "$kvm_timeout" "$kvm1"; fi
    if [ "$kvm2" -gt 0 ]; then run_one kvm2 2 1 "$kvm_timeout" "$kvm2"; fi
    if [ "$kvm4" -gt 0 ]; then run_one kvm4 4 1 "$kvm_timeout" "$kvm4"; fi
    if [ "$tcg1" -gt 0 ]; then run_one tcg1 1 0 "$tcg_timeout" "$tcg1"; fi
    if [ "$tcg2" -gt 0 ]; then run_one tcg2 2 0 "$tcg_timeout" "$tcg2"; fi
    if [ "$tcg4" -gt 0 ]; then run_one tcg4 4 0 "$tcg_timeout" "$tcg4"; fi
fi

echo "smp-boot-soak: PASS all requested boots"
echo "smp-boot-soak: summary=$out/summary.txt"
cat "$out/summary.txt"
