#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S85 umbrella SMP reliability stress matrix.
#
# One cell is one subsystem campaign on one CPU shape. The subsystem runners own their workload
# (the lock-time guest runs 50 iterations, the memory runner repeats boots to its time-box, the
# IPC, libc and VFS fixtures loop internally); this runner owns the ordered matrix, the per-cell
# wall-clock cap, the stop-on-first-failure rule and the result record. No cell is retried: a
# failure is preserved and the matrix stops, so a flake is never hidden.
#
# usage: sh tests/smp/matrix/run.sh [--mode MODES] [--cell NAMES] [--out DIR] [--no-build]
#
#   --mode MODES  comma-separated tcg4, kvm2, kvm4 (default: all three)
#   --cell NAMES  comma-separated cell subset, for a single-cell rerun (default: all)
#   --out DIR     output root (default build/smp-matrix/<UTC>)
#   --no-build    reuse the already built memory fixture and image
#
# Cells per mode: lock-time (S85a), memory (S85b), ipc (S85c), libc-threads and
# smp-libc-concurrency (S85d), posix-fs-smp (S85e), sched saturation, and the S209 TLB
# ack-order case on tcg4 only (its qtest case is TCG-only).
#
# Caps are the expected wall time plus a proportional margin, measured on the S85 rev 505 host
# (20 cores, load 9-14 from co-tenant lanes): one TCG memory boot 275 s, one KVM memory boot
# 18 s, libc-threads-kvm4 97 s, posix-fs-smp-kvm4 86 s, sched-saturation-kvm4 25 s, lock-time
# TCG 40 s. The memory cell is time-boxed at 600 s because a 50-boot campaign is hours per
# mode on a shared host; the completed boot count and p90 are recorded by tests/smp/memory.
#
# Exit: 0 all selected cells passed; 1 a cell failed (preserved, matrix stopped); 2 bad
# invocation.

set -u
LC_ALL=C
export LC_ALL

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd -P)
cd "$ROOT" || exit 1

ALL_MODES="tcg4 kvm2 kvm4"
MEM_ITERATIONS=50
MEM_TIMEBOX=600
SCHED_ITERATIONS=5

MODES=
CELLS=
OUT=
NO_BUILD=0
cells=0
passed=0

usage() {
    sed -n '6,32p' "$0" | sed 's/^# \{0,1\}//'
}

add_modes() {
    old_ifs=$IFS
    IFS=,
    for requested in $1; do
        [ -n "$requested" ] || continue
        case $requested in
            tcg4 | kvm2 | kvm4) ;;
            *)
                echo "smp-matrix: unknown mode $requested (tcg4,kvm2,kvm4)" >&2
                exit 2
                ;;
        esac
        MODES="${MODES}${MODES:+ }$requested"
    done
    IFS=$old_ifs
}

add_cells() {
    old_ifs=$IFS
    IFS=,
    for requested in $1; do
        [ -n "$requested" ] || continue
        case $requested in
            lock-time | memory | ipc | libc-threads | libc-concurrency | posix-fs-smp | sched | shootdown) ;;
            *)
                echo "smp-matrix: unknown cell $requested" >&2
                exit 2
                ;;
        esac
        CELLS="${CELLS}${CELLS:+ }$requested"
    done
    IFS=$old_ifs
}

want_cell() {
    [ -z "$CELLS" ] && return 0
    case " $CELLS " in
        *" $1 "*) return 0 ;;
    esac
    return 1
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --mode)
            [ "$#" -ge 2 ] || { echo "smp-matrix: --mode needs a value" >&2; exit 2; }
            add_modes "$2"
            shift 2
            ;;
        --cell)
            [ "$#" -ge 2 ] || { echo "smp-matrix: --cell needs a value" >&2; exit 2; }
            add_cells "$2"
            shift 2
            ;;
        --out)
            [ "$#" -ge 2 ] || { echo "smp-matrix: --out needs a value" >&2; exit 2; }
            OUT=$2
            shift 2
            ;;
        --no-build)
            NO_BUILD=1
            shift
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            echo "smp-matrix: unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

[ -n "$MODES" ] || MODES=$ALL_MODES
[ -n "$OUT" ] || OUT=build/smp-matrix/$(date -u +%Y%m%dT%H%M%SZ)
mkdir -p "$OUT" || exit 2

record_host() {
    {
        printf 'utc=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
        printf 'commit=%s\n' "$(git rev-parse HEAD 2>/dev/null || echo unknown)"
        printf 'branch=%s\n' "$(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo unknown)"
        printf 'dirty=%s\n' "$(git status --porcelain 2>/dev/null | wc -l)"
        printf 'nproc=%s\n' "$(nproc 2>/dev/null || echo unknown)"
        printf 'loadavg=%s\n' "$(cat /proc/loadavg 2>/dev/null || echo unknown)"
        printf 'kvm='; ls -l /dev/kvm 2>&1 || true
        printf 'qemu='; qemu-system-x86_64 --version 2>&1 | head -n 1 || true
    } > "$1" 2>/dev/null || true
}

cap_for() {
    case "$1:$2" in
        tcg4:lock-time) printf '200' ;;
        tcg4:memory) printf '1500' ;;
        tcg4:ipc) printf '300' ;;
        tcg4:libc-threads) printf '400' ;;
        tcg4:libc-concurrency) printf '240' ;;
        tcg4:posix-fs-smp) printf '400' ;;
        tcg4:sched) printf '600' ;;
        tcg4:shootdown) printf '200' ;;
        kvm2:lock-time | kvm4:lock-time) printf '200' ;;
        kvm2:memory | kvm4:memory) printf '1000' ;;
        kvm2:ipc | kvm4:ipc) printf '240' ;;
        kvm2:libc-threads | kvm4:libc-threads) printf '400' ;;
        kvm2:libc-concurrency | kvm4:libc-concurrency) printf '240' ;;
        kvm2:posix-fs-smp | kvm4:posix-fs-smp) printf '400' ;;
        kvm2:sched | kvm4:sched) printf '600' ;;
        *) printf '' ;;
    esac
}

finish() {
    {
        printf 'S85 SMP reliability matrix\n'
        printf 'commit=%s\n' "$(git rev-parse HEAD 2>/dev/null || echo unknown)"
        printf 'modes=%s\n' "$MODES"
        printf 'cells=%s passed=%s\n' "$cells" "$passed"
    } > "$OUT/summary.txt"
    if [ "$cells" -ne "$passed" ]; then
        printf 'smp-matrix: FAILED cells=%s passed=%s (logs in %s)\n' "$cells" "$passed" "$OUT" >&2
        exit 1
    fi
    printf 'smp-matrix: PASSED cells=%s modes=%s\n' "$cells" "$MODES"
}

run_cell() {
    mode=$1
    cell=$2
    shift 2

    cap=$(cap_for "$mode" "$cell")
    if [ -z "$cap" ]; then
        echo "smp-matrix: no cap entry for mode=$mode cell=$cell" >&2
        exit 2
    fi

    log=$OUT/$mode-$cell.log
    start=$(date +%s%N)
    timeout --kill-after=5 "$cap" "$@" > "$log" 2>&1
    rc=$?
    end=$(date +%s%N)
    duration_ms=$(( (end - start) / 1000000 ))

    cells=$((cells + 1))
    printf '%s\t%s\t%s\t%s\t%s\n' "$mode" "$cell" "$rc" "$duration_ms" "$log" >> "$OUT/results.tsv"

    if [ "$rc" -ne 0 ]; then
        {
            printf 'mode=%s cell=%s rc=%s duration_ms=%s cap_s=%s\n' \
                "$mode" "$cell" "$rc" "$duration_ms" "$cap"
            printf 'log=%s\n' "$log"
        } > "$OUT/FAILED"
        tail -n 20 "$log" >&2
        finish
    fi

    passed=$((passed + 1))
    printf 'smp-matrix: PASS mode=%s cell=%s duration_ms=%s\n' "$mode" "$cell" "$duration_ms"
}

run_mode() {
    mode=$1
    case $mode in
        tcg4)
            lock_case=tests/smp/lock-time/lock-time-tcg.toml
            mem_mode=tcg
            ipc_accel=tcg
            ipc_smp=4
            kvm_suffix=
            sched_mode=smp1
            ;;
        kvm2)
            lock_case=tests/smp/lock-time/lock-time-kvm2.toml
            mem_mode=kvm2
            ipc_accel=kvm
            ipc_smp=2
            kvm_suffix=-kvm2
            sched_mode=kvm2
            ;;
        kvm4)
            lock_case=tests/smp/lock-time/lock-time-kvm4.toml
            mem_mode=kvm4
            ipc_accel=kvm
            ipc_smp=4
            kvm_suffix=-kvm4
            sched_mode=kvm4
            ;;
    esac

    want_cell lock-time &&
        run_cell "$mode" lock-time cargo xtask qtest --case "$lock_case" --arch x86_64

    if want_cell memory; then
        if [ "$NO_BUILD" -eq 1 ]; then
            run_cell "$mode" memory sh tests/smp/memory/run.sh "$mem_mode" \
                --iterations "$MEM_ITERATIONS" --timebox "$MEM_TIMEBOX" --no-build
        else
            run_cell "$mode" memory sh tests/smp/memory/run.sh "$mem_mode" \
                --iterations "$MEM_ITERATIONS" --timebox "$MEM_TIMEBOX"
        fi
    fi

    want_cell ipc && run_cell "$mode" ipc sh tests/smp/ipc/run.sh "$ipc_accel" "$ipc_smp"
    want_cell libc-threads &&
        run_cell "$mode" libc-threads cargo xtask qtest --case "libc-threads$kvm_suffix" --arch x86_64
    want_cell libc-concurrency &&
        run_cell "$mode" libc-concurrency cargo xtask qtest --case "smp-libc-concurrency$kvm_suffix" --arch x86_64
    want_cell posix-fs-smp &&
        run_cell "$mode" posix-fs-smp cargo xtask qtest --case "posix-fs-smp$kvm_suffix" --arch x86_64
    want_cell sched &&
        run_cell "$mode" sched sh tests/smp/sched/run.sh "$sched_mode" --iterations "$SCHED_ITERATIONS"

    if [ "$mode" = tcg4 ] && want_cell shootdown; then
        run_cell "$mode" shootdown cargo xtask qtest --case tests/smp/shootdown/ack-order.toml --arch x86_64
    fi
}

record_host "$OUT/host-before.txt"
if [ ! -f "$OUT/results.tsv" ]; then
    printf 'mode\tcell\trc\tduration_ms\tlog\n' > "$OUT/results.tsv"
fi

for mode in $MODES; do
    echo "smp-matrix: mode=$mode"
    run_mode "$mode"
done

record_host "$OUT/host-after.txt"
finish
