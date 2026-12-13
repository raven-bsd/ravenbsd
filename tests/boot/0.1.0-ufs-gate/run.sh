#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S786: the 0.1.0 UFS image boot and remote-access gate. Boots the two-disk
# 0.1.0-ufs preflight image for the requested accelerator and vCPU count and
# asserts the UFS2 read-write root, the brush login, the host-to-guest SSH
# command leg with a wrong-password refusal, marker persistence and a clean
# poweroff. The KVM `-smp 4` cell also enforces the strict DR-72 boot budget.
#
# The ESP is the sibling `build/<arch>/0.1.0-ufs-root.img` preflight pair: the
# builder writes the ESP to `--output` and the UFS root disk next to it.

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
here_logical=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/../../.." && pwd -P)
root_logical=$(CDPATH= cd -- "$here_logical/../../.." && pwd)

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
# The 0.1.0 release profile boots four vCPUs. Defaulting the optional `--smp`
# keeps the pre-S786 S85m acceptance invocation (`--arch ... --accel ...`)
# runnable against this superseding harness without changing an explicit cell.
smp=4
mutation=none
out=
image=
disk=
runs=1

usage() {
    cat <<'EOF'
usage:
  run.sh --accel kvm|tcg [--smp N] [--arch x86_64] [--reuse-image ESP]
         [--disk ROOT] [--mutation none|root-readonly] [--runs N] [--out DIR]
  run.sh --help

  --accel        QEMU accelerator; kvm requires an accessible /dev/kvm
  --smp          vCPU count passed to QEMU (default 4, the 0.1.0 release count)
  --reuse-image  existing 0.1.0-ufs ESP; skip the image build
  --disk         existing UFS root disk (default the builder sibling)
  --mutation     root-readonly attaches the UFS root read-only; the gate must
                 fail at the ufs-mount stage
  --runs         repeat the same cell N times (KVM-4 boot-budget runs)
  --out          evidence directory (default tickets/evidence/artifacts/S786)
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --arch) arch=$2; shift 2 ;;
        --accel) accel=$2; shift 2 ;;
        --smp) smp=$2; shift 2 ;;
        --reuse-image) image=$2; shift 2 ;;
        --disk) disk=$2; shift 2 ;;
        --mutation) mutation=$2; shift 2 ;;
        --runs) runs=$2; shift 2 ;;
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
    x86_64|aarch64) ;;
    *) echo "gate: unsupported arch $arch" >&2; exit 2 ;;
esac
case "$smp" in
    ''|*[!0-9]*) echo "gate: invalid smp count $smp" >&2; exit 2 ;;
esac
case "$runs" in
    ''|*[!0-9]*) echo "gate: invalid run count $runs" >&2; exit 2 ;;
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
    out=$prjmgmt/tickets/evidence/artifacts/S786
fi
mkdir -p "$out"

PYTHONDONTWRITEBYTECODE=1 python3 "$here/gate_ut.py" >"$out/unit-tests.log" 2>&1 || {
    echo "gate: FAIL stage=unit-tests log=$out/unit-tests.log" >&2
    tail -n 20 "$out/unit-tests.log" >&2
    exit 1
}

if [ -n "$image" ]; then
    case "$image" in
        /*) ;;
        *) image=$root/$image ;;
    esac
else
    image=$root/build/s786/$arch/0.1.0-ufs-esp.img
    mkdir -p "$root/build/s786/$arch"
    echo "gate: building profile 0.1.0-ufs for $arch"
    if ! (cd "$root" && cargo xtask image --arch "$arch" --profile 0.1.0-ufs --output "$image") \
        >"$out/image-build-$arch-$accel-smp$smp.log" 2>&1; then
        echo "gate: FAIL stage=image log=$out/image-build-$arch-$accel-smp$smp.log" >&2
        tail -n 20 "$out/image-build-$arch-$accel-smp$smp.log" >&2
        exit 1
    fi
fi

[ -f "$image" ] || { echo "gate: missing image $image" >&2; exit 1; }
if [ -z "$disk" ]; then
    disk=$root/build/$arch/0.1.0-ufs-root.img
else
    case "$disk" in
        /*) ;;
        *) disk=$root/$disk ;;
    esac
fi
[ -f "$disk" ] || { echo "gate: missing root disk $disk" >&2; exit 1; }

status=0
total_timeout=300
ssh_timeout=240
if [ "$accel" = tcg ]; then
    total_timeout=1700
    ssh_timeout=1400
fi
run=1
while [ "$run" -le "$runs" ]; do
    tag=
    if [ "$runs" -gt 1 ]; then
        tag=run$run
    fi
    python3 "$here/gate.py" \
        --arch "$arch" \
        --accel "$accel" \
        --smp "$smp" \
        --mutation "$mutation" \
        --esp "$image" \
        --disk "$disk" \
        --root "$root" \
        --out "$out" \
        --total-timeout "$total_timeout" \
        --ssh-timeout "$ssh_timeout" \
        --tag "$tag" || status=$?
    run=$((run + 1))
done

if [ "$mutation" != none ] && [ "$status" -eq 1 ]; then
    echo "mutation: $mutation rejected by the gate (expected)"
fi
exit "$status"
