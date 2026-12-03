#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-132: one boot cell of the 0.1.0 RC1 extended image. Builds the image from
# the green guest smoke set unless an image is supplied, then asserts the staged
# payload bytes, runs the unmodified S786 release gate rows, the K600-124 DTrace
# cell and the K600-123 installed smoke for the staged set.
#
# The cell is one QEMU boot per stage on the exact same image pair; no stage
# result is copied from the host or from another cell.
#
# Usage:
#   run.sh --accel kvm|tcg --smp N [--arch x86_64] [--reuse-image ESP]
#          [--disk ROOT] [--out DIR] [--no-build]
#
# Exit codes: 0 pass; 1 a stage failed; 2 usage or setup; 77 missing evidence
# input (the K600-123 smoke runner is not in this tree yet).

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
root=$(CDPATH= cd -- "$here/../../.." && pwd -P)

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

PYTHONDONTWRITEBYTECODE=1
export PYTHONDONTWRITEBYTECODE

arch=x86_64
accel=
smp=
image=
disk=
out=
rebuild=1

usage() {
    cat <<'EOF'
usage:
  run.sh --accel kvm|tcg --smp N [--arch x86_64] [--reuse-image ESP]
         [--disk ROOT] [--out DIR] [--no-build]
  run.sh --help

  --accel        QEMU accelerator; kvm requires an accessible /dev/kvm
  --smp          vCPU count passed to QEMU (`-smp N`)
  --reuse-image  existing RC1 ESP; skip the image build
  --disk         existing RC1 UFS root disk (default the builder sibling)
  --out          evidence directory (default tickets/evidence/artifacts/K600-132)
  --no-build     reuse the package build tree when building the image
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --arch) arch=$2; shift 2 ;;
        --accel) accel=$2; shift 2 ;;
        --smp) smp=$2; shift 2 ;;
        --reuse-image) image=$2; rebuild=0; shift 2 ;;
        --disk) disk=$2; shift 2 ;;
        --out) out=$2; shift 2 ;;
        --no-build) no_build=1; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done

[ -n "$accel" ] || { usage >&2; exit 2; }
[ -n "$smp" ] || { usage >&2; exit 2; }
case "$accel" in kvm|tcg) ;; *) echo "rc1: unsupported accelerator $accel" >&2; exit 2 ;; esac
case "$arch" in x86_64) ;; *) echo "rc1: unsupported arch $arch" >&2; exit 2 ;; esac

if [ -z "$out" ]; then
    if [ -n "${RAVEN_PRJMGMT:-}" ]; then
        prjmgmt=$RAVEN_PRJMGMT
    else
        prjmgmt=$(find_prjmgmt "$root") || {
            echo "rc1: cannot locate ravenbsd-prjmgmt; set RAVEN_PRJMGMT" >&2
            exit 2
        }
    fi
    out=$prjmgmt/tickets/evidence/artifacts/K600-132
fi
mkdir -p "$out"

python3 "$here/rc1_image_ut.py" >"$out/unit-tests.log" 2>&1 || {
    echo "rc1: FAIL stage=unit-tests log=$out/unit-tests.log" >&2
    tail -n 20 "$out/unit-tests.log" >&2
    exit 1
}
python3 "$here/gate_ut.py" >>"$out/unit-tests.log" 2>&1 || {
    echo "rc1: FAIL stage=unit-tests log=$out/unit-tests.log" >&2
    tail -n 20 "$out/unit-tests.log" >&2
    exit 1
}

if [ -n "$image" ]; then
    case "$image" in /*) ;; *) image=$root/$image ;; esac
else
    image=$root/build/rc1/$arch/0.1.0-ufs-extended-esp.img
    build_args="--stage"
    if [ "${no_build:-0}" = 1 ]; then
        build_args="$build_args --no-build"
    fi
    echo "rc1: building profile 0.1.0-ufs-extended for $arch"
    if ! (cd "$root" && sh scripts/rc1-image.sh $build_args) \
        >"$out/image-build-$arch-$accel-smp$smp.log" 2>&1; then
        echo "rc1: FAIL stage=image log=$out/image-build-$arch-$accel-smp$smp.log" >&2
        tail -n 20 "$out/image-build-$arch-$accel-smp$smp.log" >&2
        exit 1
    fi
fi

[ -f "$image" ] || { echo "rc1: missing image $image" >&2; exit 1; }
if [ -z "$disk" ]; then
    disk=$root/build/$arch/0.1.0-ufs-extended-root.img
else
    case "$disk" in /*) ;; *) disk=$root/$disk ;; esac
fi
[ -f "$disk" ] || { echo "rc1: missing root disk $disk" >&2; exit 1; }

exec python3 "$here/gate.py" \
    --arch "$arch" \
    --accel "$accel" \
    --smp "$smp" \
    --esp "$image" \
    --disk "$disk" \
    --root "$root" \
    --out "$out"
