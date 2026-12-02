#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-150: per-process syscall trace with decoded paths on the 0.1.0 UFS image.
#
# Builds (or reuses) the release image, asserts the staged /bin/dtrace marker in
# the raw persistent root, then boots the image and runs the strace gate: the
# `-p PID` filter on the sshd -D listener, the decoded path/args/return/errno of
# the rexec child, the absent-open fixture, a package binary and the wrong-target
# mutation. The K600-124 cell is a separate command and stays unchanged.
#
# Usage:
#   strace-check.sh --accel kvm|tcg --smp N [--arch x86_64]
#                   [--reuse-image ESP] [--disk ROOT] [--out DIR]
#
# Exit codes: 0 pass; 1 a stage failed (the gate prints the stage and manifest);
# 2 usage or setup.

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
here_logical=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/../.." && pwd -P)
root_logical=$(CDPATH= cd -- "$here_logical/../.." && pwd)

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
accel=
smp=
image=
disk=
out=

usage() {
    cat <<'EOF'
usage:
  strace-check.sh --accel kvm|tcg --smp N [--arch x86_64]
                  [--reuse-image ESP] [--disk ROOT] [--out DIR]
  strace-check.sh --help

  --accel        QEMU accelerator; kvm requires an accessible /dev/kvm
  --smp          vCPU count passed to QEMU (`-smp N`)
  --reuse-image  existing 0.1.0-ufs preflight ESP; skip the image build
  --disk         existing UFS root disk (default the builder sibling)
  --out          evidence directory (default tickets/evidence/artifacts/K600-150)
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --arch) arch=$2; shift 2 ;;
        --accel) accel=$2; shift 2 ;;
        --smp) smp=$2; shift 2 ;;
        --reuse-image) image=$2; shift 2 ;;
        --disk) disk=$2; shift 2 ;;
        --out) out=$2; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done

[ -n "$accel" ] || { usage >&2; exit 2; }
[ -n "$smp" ] || { usage >&2; exit 2; }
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
    out=$prjmgmt/tickets/evidence/artifacts/K600-150
fi
mkdir -p "$out"

suffix=$arch-$accel-smp$smp

echo "k600-150: unit tests"
if ! PYTHONDONTWRITEBYTECODE=1 python3 "$here/strace_gate_ut.py" >"$out/unit-tests.log" 2>&1; then
    echo "k600-150: FAIL stage=unit-tests log=$out/unit-tests.log" >&2
    tail -n 20 "$out/unit-tests.log" >&2
    exit 1
fi

if [ -n "$image" ]; then
    case "$image" in
        /*) ;;
        *) image=$root/$image ;;
    esac
else
    image=$root/build/k600-150/$arch/0.1.0-ufs-esp.img
    mkdir -p "$root/build/k600-150/$arch"
    echo "k600-150: image: building profile 0.1.0-ufs for $arch"
    if ! (cd "$root" && timeout 900 cargo xtask image --arch "$arch" \
        --profile 0.1.0-ufs --output "$image") \
        >"$out/image-build-$suffix.log" 2>&1; then
        echo "k600-150: FAIL stage=image log=$out/image-build-$suffix.log" >&2
        tail -n 20 "$out/image-build-$suffix.log" >&2
        exit 1
    fi
fi

[ -f "$image" ] || { echo "k600-150: missing image $image" >&2; exit 1; }
if [ -z "$disk" ]; then
    disk=$root/build/$arch/0.1.0-ufs-root.img
else
    case "$disk" in
        /*) ;;
        *) disk=$root/$disk ;;
    esac
fi
[ -f "$disk" ] || { echo "k600-150: missing root disk $disk" >&2; exit 1; }

echo "k600-150: image: asserting the staged tracer in the raw UFS root"
status=0
PYTHONDONTWRITEBYTECODE=1 python3 "$here/strace_gate.py" --check-image \
    --arch "$arch" --accel "$accel" --smp "$smp" \
    --disk "$disk" --out "$out" || status=$?
if [ "$status" -ne 0 ]; then
    echo "k600-150: FAIL stage=tracer exit=$status" >&2
    exit "$status"
fi

echo "k600-150: strace: driving the per-process trace for $suffix"
status=0
PYTHONDONTWRITEBYTECODE=1 python3 "$here/strace_gate.py" \
    --arch "$arch" --accel "$accel" --smp "$smp" \
    --esp "$image" --disk "$disk" --out "$out" || status=$?
if [ "$status" -ne 0 ]; then
    echo "k600-150: FAIL stage=strace exit=$status" >&2
    exit "$status"
fi

echo "k600-150: PASS cell=$suffix evidence=$out"
