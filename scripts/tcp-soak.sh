#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K285 TCP soak harness. Builds the tcp-soak profile image (the release wiring plus nc
# and the guest TCP workload), boots it in a foreground QEMU supervised by
# scripts/tcp-soak-driver.py, and fails on a workload error, a boot timeout, a QEMU
# exit or a missing cycle-done heartbeat (stall). A stall is a failure, never a retry:
# the driver dumps the last socket-state and serial evidence and exits non-zero. Logs
# and the summary are preserved under build/tcp-soak/run-<stamp>/.
#
# `--check` is the fast script-level proof: it validates the host tools/firmware and
# runs the driver's injected-stall and selector selftests. It never boots QEMU and
# never claims a 24 h pass.
#
# B800 release smoke matrix (x86_64, 600 s workload each):
#   timeout 1200 sh scripts/tcp-soak.sh --accel kvm --smp 1 --duration 600 --interval 5
#   timeout 1200 sh scripts/tcp-soak.sh --accel kvm --smp 2 --duration 600 --interval 5
#   timeout 1200 sh scripts/tcp-soak.sh --accel kvm --smp 4 --duration 600 --interval 5
#   timeout 1800 sh scripts/tcp-soak.sh --accel tcg --smp 4 --duration 600 --interval 5
#
# The owner's 24 h command is `timeout 90000 make tcp-soak-24h` (86400 s workload +
# 3600 s margin). The per-cell equivalent with a hashed evidence manifest is:
#   timeout 90000 sh scripts/tcp-soak-evidence.sh --run --accel kvm --smp 4 \
#       --duration 86400 --interval 30 --stall 300

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd -P)
cd "$root"

duration=600
interval=10
stall=
port=7000
profile=tcp-soak
arch=x86_64
smp=4
accel=auto
image=
out_root=build/tcp-soak
build=0
check=0
qemu=${TCP_SOAK_QEMU:-}
code=
vars=

usage() {
    cat <<'EOF'
usage: sh scripts/tcp-soak.sh [options]

  --duration S     workload duration in seconds (default 600, the bounded smoke)
  --interval S     seconds between cycles (default 10)
  --stall S        missing-cycle-done stall threshold (default max(30, interval*4))
  --port P         guest echo port (default 7000)
  --profile NAME   image profile (default tcp-soak)
  --arch A         x86_64 or aarch64 (default x86_64)
  --smp N          guest CPUs: 1, 2 or 4 (default 4)
  --accel A        kvm, tcg or auto (default auto: KVM when /dev/kvm is usable)
  --image PATH     case-specific image (default build/tcp-soak/image-<arch>.img)
  --build          rebuild the tcp-soak image
  --out DIR        log root (default build/tcp-soak)
  --check          validate tools/firmware and run the driver selftests; no QEMU
  -h, --help       show this help

The --check path is the only one used by script-level selftests. A real run builds the
matching <arch> image unless it already exists; the image is built from the clean
checkout at HEAD. Each cell runs a real guest echo workload and fails on a workload
error, boot timeout, QEMU exit or missing cycle-done heartbeat; a stall is a failure,
never a retry.
EOF
}

die() {
    echo "tcp-soak: $*" >&2
    exit 2
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --duration) [ "$#" -ge 2 ] || die "--duration needs a value"; duration=$2; shift 2 ;;
        --interval) [ "$#" -ge 2 ] || die "--interval needs a value"; interval=$2; shift 2 ;;
        --stall) [ "$#" -ge 2 ] || die "--stall needs a value"; stall=$2; shift 2 ;;
        --port) [ "$#" -ge 2 ] || die "--port needs a value"; port=$2; shift 2 ;;
        --profile) [ "$#" -ge 2 ] || die "--profile needs a value"; profile=$2; shift 2 ;;
        --arch) [ "$#" -ge 2 ] || die "--arch needs a value"; arch=$2; shift 2 ;;
        --smp) [ "$#" -ge 2 ] || die "--smp needs a value"; smp=$2; shift 2 ;;
        --accel) [ "$#" -ge 2 ] || die "--accel needs a value"; accel=$2; shift 2 ;;
        --image) [ "$#" -ge 2 ] || die "--image needs a value"; image=$2; shift 2 ;;
        --build) build=1; shift ;;
        --out) [ "$#" -ge 2 ] || die "--out needs a value"; out_root=$2; shift 2 ;;
        --check) check=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; die "unknown argument: $1" ;;
    esac
done

case $duration in ''|*[!0-9]*) die "duration must be a positive integer: $duration" ;; esac
case $interval in ''|*[!0-9]*) die "interval must be a positive integer: $interval" ;; esac
case $port in ''|*[!0-9]*) die "port must be a positive integer: $port" ;; esac
[ "$duration" -gt 0 ] || die "duration must be positive"
[ "$interval" -gt 0 ] || die "interval must be positive"
[ "$port" -ge 1 ] && [ "$port" -le 65535 ] || die "port must be 1..65535"
if [ -z "$stall" ]; then
    stall=$((interval * 4))
    [ "$stall" -lt 30 ] && stall=30
fi
case $stall in ''|*[!0-9]*) die "stall must be a positive integer: $stall" ;; esac
[ "$stall" -gt 0 ] || die "stall must be positive"

case $arch in
    x86_64|aarch64) ;;
    *) die "arch must be x86_64 or aarch64: $arch" ;;
esac
case $smp in
    1|2|4) ;;
    *) die "smp must be 1, 2 or 4: $smp" ;;
esac
case $accel in
    auto|kvm|tcg) ;;
    *) die "accel must be kvm, tcg or auto: $accel" ;;
esac

[ -n "$qemu" ] || qemu=qemu-system-$arch
if [ "$arch" = aarch64 ]; then
    [ -n "$code" ] || code=${RAVEN_AAVMF_CODE:-/usr/share/AAVMF/AAVMF_CODE.fd}
    [ -n "$vars" ] || vars=${RAVEN_AAVMF_VARS:-/usr/share/AAVMF/AAVMF_VARS.fd}
else
    [ -n "$code" ] || code=${RAVEN_OVMF_CODE:-/usr/share/OVMF/OVMF_CODE_4M.fd}
    [ -n "$vars" ] || vars=${RAVEN_OVMF_VARS:-/usr/share/OVMF/OVMF_VARS_4M.fd}
fi
[ -n "$image" ] || image=build/tcp-soak/image-$arch.img

resolved_accel=$accel
if [ "$accel" = auto ]; then
    if [ -r /dev/kvm ] && [ -w /dev/kvm ]; then
        resolved_accel=kvm
    else
        resolved_accel=tcg
    fi
fi
if [ "$resolved_accel" = kvm ] && { [ ! -r /dev/kvm ] || [ ! -w /dev/kvm ]; }; then
    die "accel kvm requested but /dev/kvm is not readable/writable"
fi

driver=$root/scripts/tcp-soak-driver.py

check_tools() {
    command -v python3 >/dev/null 2>&1 || die "python3 not found"
    command -v "$qemu" >/dev/null 2>&1 || die "$qemu not found"
    command -v timeout >/dev/null 2>&1 || die "timeout not found"
    [ -f "$code" ] || die "$arch firmware code not found: $code"
    [ -f "$vars" ] || die "$arch firmware vars not found: $vars"
    python3 "$driver" --selftest || die "driver selftest failed"
}

if [ "$check" -eq 1 ]; then
    check_tools
    echo "tcp-soak: check PASS (tools, firmware, stall and selector selftests, $arch $resolved_accel -smp $smp)"
    exit 0
fi

check_tools

if [ "$build" -eq 1 ] || [ ! -f "$image" ]; then
    if [ -n "$(git status --porcelain -- . ':!build')" ]; then
        die "worktree is dirty; commit the tcp-soak harness before building the image"
    fi
    mkdir -p "$out_root"
    echo "tcp-soak: building the $profile $arch image (this is the first-run cost)"
    RAVEN_USER_RELEASE=1 cargo xtask image --arch "$arch" --profile "$profile" --output "$image"
fi

[ -f "$image" ] || die "image not found: $image"

stamp=$(date -u +%Y%m%dT%H%M%SZ)
run=$out_root/run-$stamp-$arch-$resolved_accel-smp$smp
mkdir -p "$run"
commit=$(git rev-parse HEAD)
echo "tcp-soak: run=$run image=$image profile=$profile arch=$arch smp=$smp accel=$resolved_accel duration=${duration}s interval=${interval}s stall=${stall}s port=${port} commit=$commit"

if python3 "$driver" \
    --image "$image" \
    --qemu "$qemu" \
    --arch "$arch" \
    --smp "$smp" \
    --accel "$accel" \
    --code "$code" \
    --vars "$vars" \
    --duration "$duration" \
    --interval "$interval" \
    --stall "$stall" \
    --port "$port" \
    --out "$run" \
    --profile "$profile" \
    --commit "$commit"; then
    code_status=0
else
    code_status=$?
fi
if [ "$code_status" -eq 0 ]; then
    echo "tcp-soak: PASS summary=$run/summary.json serial=$run/serial.log socket-state=$run/socket-state.log"
else
    echo "tcp-soak: FAIL summary=$run/summary.json evidence=$run/stall-evidence.txt" >&2
fi
exit "$code_status"
