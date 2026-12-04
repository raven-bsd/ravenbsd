#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-151: real-bug DTrace traces on the 0.1.0 UFS release image.
#
# One case per invocation: sshd-d, perl, zsh, netcat or gawk. The case boots
# the release image, stages the built pool binary into a private copy of the
# writable UFS root, arms the per-process syscall provider with direct-child
# follow, runs the documented failing operation and records the decoded
# syscall/path/args/return/errno lines plus the target's stdout/stderr/exit.
#
# Usage:
#   run.sh --case sshd-d|perl|zsh|netcat|gawk --accel kvm|tcg --smp N
#          [--arch x86_64] [--image ESP] [--disk ROOT] [--out DIR] [--pool DIR]
#
# Exit codes: 0 pass; 2 usage/setup; the gate's 3..20 stage code otherwise.

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
here_logical=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/../../../.." && pwd -P)
root_logical=$(CDPATH= cd -- "$here_logical/../../../.." && pwd)

find_prjmgmt() {
    base=$1
    while [ "$base" != "/" ]; do
        if [ -f "$base/ravenbsd-prjmgmt/Makefile" ]; then
            printf '%s\n' "$base/ravenbsd-prjmgmt"
            return 0
        fi
        base=$(dirname "$base")
    done
    return 1
}

arch=x86_64
accel=kvm
smp=2
case_name=
image=
disk=
out=
pool=${RAVEN_PACKAGE_POOL:-/media/bo/Rustworx/work/k600-build/x86_64}

usage() {
    cat <<'EOF'
usage:
  run.sh --case sshd-d|perl|zsh|netcat|gawk --accel kvm|tcg --smp N
         [--arch x86_64] [--image ESP] [--disk ROOT] [--out DIR] [--pool DIR]
  run.sh --help

  --case   the ticket target to trace
  --accel  QEMU accelerator; kvm requires an accessible /dev/kvm
  --smp    vCPU count passed to QEMU (`-smp N`)
  --image  existing 0.1.0-ufs preflight ESP; skip the image build
  --disk   existing UFS root disk (default build/<arch>/0.1.0-ufs-root.img)
  --out    evidence directory (default tickets/evidence/artifacts/K600-151)
  --pool   built K600 package pool root (env RAVEN_PACKAGE_POOL)
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --case) case_name=$2; shift 2 ;;
        --arch) arch=$2; shift 2 ;;
        --accel) accel=$2; shift 2 ;;
        --smp) smp=$2; shift 2 ;;
        --image) image=$2; shift 2 ;;
        --disk) disk=$2; shift 2 ;;
        --out) out=$2; shift 2 ;;
        --pool) pool=$2; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done

[ -n "$case_name" ] || { usage >&2; exit 2; }
case "$case_name" in
    sshd-d|perl|zsh|netcat|gawk) ;;
    *) echo "gate: unsupported case $case_name" >&2; exit 2 ;;
esac
case "$accel" in
    kvm|tcg) ;;
    *) echo "gate: unsupported accelerator $accel" >&2; exit 2 ;;
esac
case "$arch" in
    x86_64) ;;
    *) echo "gate: unsupported arch $arch" >&2; exit 2 ;;
esac
case "$smp" in
    ''|*[!0-9]*) echo "gate: invalid smp count $smp" >&2; exit 2 ;;
esac
[ -d "$pool" ] || { echo "gate: missing package pool $pool" >&2; exit 2; }
export RAVEN_PACKAGE_POOL=$pool

if [ -z "$out" ]; then
    if [ -n "${RAVEN_PRJMGMT:-}" ]; then
        prjmgmt=$RAVEN_PRJMGMT
    else
        prjmgmt=$(find_prjmgmt "$root_logical" || find_prjmgmt "$root") || prjmgmt=
        [ -n "$prjmgmt" ] || {
            echo "gate: cannot locate ravenbsd-prjmgmt; set RAVEN_PRJMGMT" >&2
            exit 2
        }
    fi
    out=$prjmgmt/tickets/evidence/artifacts/K600-151
fi
mkdir -p "$out"

suffix=$arch-$accel-smp$smp
echo "k600-151: unit tests"
if ! PYTHONDONTWRITEBYTECODE=1 timeout 60 python3 "$here/real_bugs_gate_ut.py" \
    >"$out/unit-tests.log" 2>&1; then
    echo "k600-151: FAIL stage=unit-tests log=$out/unit-tests.log" >&2
    tail -n 20 "$out/unit-tests.log" >&2
    exit 1
fi

if [ ! -x "$root/target/debug/ufs-inject" ]; then
    echo "k600-151: building host ufs-inject"
    if ! (cd "$root" && timeout 300 cargo build -p ufs-inject --bin ufs-inject) \
        >"$out/ufs-inject-build.log" 2>&1; then
        echo "k600-151: FAIL stage=ufs-inject log=$out/ufs-inject-build.log" >&2
        tail -n 20 "$out/ufs-inject-build.log" >&2
        exit 2
    fi
fi

if [ -n "$image" ]; then
    case "$image" in
        /*) ;;
        *) image=$root/$image ;;
    esac
else
    image=$root/build/k600-151/$arch/0.1.0-ufs-esp.img
    mkdir -p "$root/build/k600-151/$arch"
    echo "k600-151: image: building profile 0.1.0-ufs for $arch"
    if ! (cd "$root" && timeout 900 cargo xtask image --arch "$arch" \
        --profile 0.1.0-ufs --output "$image") \
        >"$out/image-build-$suffix.log" 2>&1; then
        echo "k600-151: FAIL stage=image log=$out/image-build-$suffix.log" >&2
        tail -n 20 "$out/image-build-$suffix.log" >&2
        exit 3
    fi
fi

[ -f "$image" ] || { echo "k600-151: missing image $image" >&2; exit 3; }
if [ -z "$disk" ]; then
    disk=$root/build/$arch/0.1.0-ufs-root.img
else
    case "$disk" in
        /*) ;;
        *) disk=$root/$disk ;;
    esac
fi
[ -f "$disk" ] || { echo "k600-151: missing root disk $disk" >&2; exit 3; }

echo "k600-151: trace: $case_name on $suffix"
status=0
PYTHONDONTWRITEBYTECODE=1 timeout 420 python3 "$here/real_bugs_gate.py" \
    --case "$case_name" --arch "$arch" --accel "$accel" --smp "$smp" \
    --esp "$image" --disk "$disk" --out "$out" || status=$?
if [ "$status" -ne 0 ]; then
    echo "k600-151: FAIL case=$case_name exit=$status" >&2
    exit "$status"
fi

echo "k600-151: PASS case=$case_name cell=$suffix evidence=$out"
