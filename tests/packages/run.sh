#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-123: run one guest package smoke suite. Boots the current 0.1.0-ufs
# release image through the S786 gate builder under the requested accelerator
# and vCPU count, logs in, stages each selected package over the proven SSH
# command channel and runs its manifest tests in the guest. The results and the
# serial record land beside each other under --out.
#
# The runner checkpoints after every package, so `--resume` continues from the
# last results.json after a guest panic, hang or forced kill.

set -eu

# The harness is imported by unittest and by the gate module; never leave
# bytecode in the tree (provenance scans every file).
PYTHONDONTWRITEBYTECODE=1
export PYTHONDONTWRITEBYTECODE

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
accel=kvm
smp=2
suite=seed
out=
image=
disk=
extra=

usage() {
    cat <<'EOF'
usage:
  run.sh --suite NAME [--accel kvm|tcg] [--smp N] [--package NAME]
         [--installed] [--resume RESULTS] [--kill-after N]
         [--require-coverage] [--reuse-image ESP] [--disk ROOT] [--out DIR]
  run.sh --help

  --suite             suite manifest under tests/packages/suites
  --accel             QEMU accelerator; kvm needs an accessible /dev/kvm
  --smp               vCPU count passed to QEMU
  --package           run only this package (repeatable)
  --installed         run the manifests against the image's installed paths
  --resume            skip the packages a previous results.json recorded green
  --kill-after        kill the guest after N packages (resume proof)
  --require-coverage  fail when a built pool row has no suite entry
  --reuse-image       existing 0.1.0-ufs ESP; skip the image build
  --disk              existing UFS root disk (default the builder sibling)
  --build-tree        package pool directory (default the shared k600-build tree)
  --out               evidence directory (default tickets/evidence/artifacts/K600-123)
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --suite) suite=$2; shift 2 ;;
        --arch) arch=$2; shift 2 ;;
        --accel) accel=$2; shift 2 ;;
        --smp) smp=$2; shift 2 ;;
        --package) extra="$extra --package $2"; shift 2 ;;
        --resume) extra="$extra --resume $2"; shift 2 ;;
        --kill-after) extra="$extra --kill-after $2"; shift 2 ;;
        --installed) extra="$extra --installed"; shift ;;
        --require-coverage) extra="$extra --require-coverage"; shift ;;
        --reuse-image) image=$2; shift 2 ;;
        --disk) disk=$2; shift 2 ;;
        --build-tree) extra="$extra --build-tree $2"; shift 2 ;;
        --out) out=$2; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done

case "$accel" in
    kvm|tcg) ;;
    *) echo "packages: unsupported accelerator $accel" >&2; exit 2 ;;
esac
case "$arch" in
    x86_64) ;;
    *) echo "packages: unsupported arch $arch" >&2; exit 2 ;;
esac
case "$smp" in
    ''|*[!0-9]*) echo "packages: invalid smp count $smp" >&2; exit 2 ;;
esac
case "$suite" in
    ''|*[!a-z0-9-]*) echo "packages: invalid suite name $suite" >&2; exit 2 ;;
esac
[ -f "$here/suites/$suite.toml" ] || {
    echo "packages: unknown suite $suite" >&2
    exit 2
}

if [ -z "$out" ]; then
    if [ -n "${RAVEN_PRJMGMT:-}" ]; then
        prjmgmt=$RAVEN_PRJMGMT
    else
        prjmgmt=$(find_prjmgmt "$root_logical" || find_prjmgmt "$root" || true)
        [ -n "$prjmgmt" ] || {
            echo "packages: cannot locate ravenbsd-prjmgmt; set RAVEN_PRJMGMT" >&2
            exit 2
        }
    fi
    out=$prjmgmt/tickets/evidence/artifacts/K600-123
fi
mkdir -p "$out"

PYTHONDONTWRITEBYTECODE=1 python3 "$here/run_ut.py" >"$out/unit-tests.log" 2>&1 || {
    echo "packages: FAIL stage=unit-tests log=$out/unit-tests.log" >&2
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
    if [ ! -f "$image" ]; then
        mkdir -p "$root/build/s786/$arch"
        echo "packages: building profile 0.1.0-ufs for $arch"
        if ! (cd "$root" && cargo xtask image --arch "$arch" --profile 0.1.0-ufs --output "$image") \
            >"$out/image-build-$arch-$accel-smp$smp.log" 2>&1; then
            echo "packages: FAIL stage=image log=$out/image-build-$arch-$accel-smp$smp.log" >&2
            tail -n 20 "$out/image-build-$arch-$accel-smp$smp.log" >&2
            exit 1
        fi
    fi
fi
[ -f "$image" ] || { echo "packages: missing image $image" >&2; exit 1; }

if [ -z "$disk" ]; then
    disk=$root/build/$arch/0.1.0-ufs-root.img
else
    case "$disk" in
        /*) ;;
        *) disk=$root/$disk ;;
    esac
fi
[ -f "$disk" ] || { echo "packages: missing root disk $disk" >&2; exit 1; }

echo "packages: suite=$suite accel=$accel smp=$smp esp=$image disk=$disk"
status=0
# shellcheck disable=SC2086
python3 "$here/run.py" \
    --suite "$suite" \
    --accel "$accel" \
    --smp "$smp" \
    --esp "$image" \
    --disk "$disk" \
    --out "$out" \
    $extra || status=$?

echo "packages: results $out/results.json"
[ -f "$out/results.md" ] && echo "packages: summary $out/results.md"
exit "$status"
