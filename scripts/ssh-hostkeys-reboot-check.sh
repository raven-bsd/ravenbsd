#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K705: two-boot host-key and sshd readiness check on the 0.1.0 UFS image.
#
# Boot 1 creates /etc/ssh/ssh_host_ed25519_key and sshd serves a host SSH
# command. Boot 2 reuses the same writable UFS root, so the key already exists.
# The check requires the ssh-hostkeys one-shot to reach its terminal success
# state and sshd to reach running on boot 2, with the same key fingerprint.
#
# The image pair is built once (`cargo xtask image --profile 0.1.0-ufs`) and is
# reused by default: the two boots are this check's subject, the product image
# build is not. Pass --build to rebuild it first.

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
here_logical=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/.." && pwd -P)
root_logical=$(CDPATH= cd -- "$here_logical/.." && pwd)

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
build=0
esp=$root/build/$arch/0.1.0-ufs-esp.img
disk=$root/build/$arch/0.1.0-ufs-root.img
out=
work=$root/build/$arch/k705-root.img

usage() {
    cat <<'EOF'
usage:
  ssh-hostkeys-reboot-check.sh [--build] [--accel kvm|tcg] [--smp N]
                               [--esp IMG] [--disk ROOT] [--out DIR]

  --build   rebuild the 0.1.0-ufs image pair before booting
  --accel   QEMU accelerator (default kvm)
  --smp     vCPU count (default 2)
  --esp     existing 0.1.0-ufs ESP image
  --disk    existing pristine UFS root image
  --out     artifact directory (default prjmgmt tickets/evidence/artifacts/K705-SSH-HOSTKEYS)
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --build) build=1; shift ;;
        --accel) accel=$2; shift 2 ;;
        --smp) smp=$2; shift 2 ;;
        --esp) esp=$2; shift 2 ;;
        --disk) disk=$2; shift 2 ;;
        --out) out=$2; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done

case "$accel" in
    kvm|tcg) ;;
    *) echo "k705: unsupported accelerator $accel" >&2; exit 2 ;;
esac
case "$smp" in
    ''|*[!0-9]*) echo "k705: invalid smp count $smp" >&2; exit 2 ;;
esac

if [ -z "$out" ]; then
    if [ -n "${RAVEN_PRJMGMT:-}" ]; then
        prjmgmt=$RAVEN_PRJMGMT
    else
        prjmgmt=$(find_prjmgmt "$root_logical") || prjmgmt=
        [ -n "$prjmgmt" ] || {
            echo "k705: cannot locate ravenbsd-prjmgmt; set RAVEN_PRJMGMT" >&2
            exit 2
        }
    fi
    out=$prjmgmt/tickets/evidence/artifacts/K705-SSH-HOSTKEYS
fi
mkdir -p "$out"

[ -r /dev/kvm ] || [ "$accel" != kvm ] || {
    echo "k705: /dev/kvm is not accessible" >&2
    exit 2
}
command -v python3 >/dev/null 2>&1 || {
    echo "k705: python3 not found" >&2
    exit 2
}

for need in "${RAVEN_OVMF_CODE:-/usr/share/OVMF/OVMF_CODE_4M.fd}" \
            "${RAVEN_OVMF_VARS:-/usr/share/OVMF/OVMF_VARS_4M.fd}"; do
    [ -f "$need" ] || {
        echo "k705: missing OVMF file $need" >&2
        exit 2
    }
done

if [ "$build" -eq 1 ]; then
    # A full 0.1.0-ufs image build is minutes long and must not be hidden under
    # the short two-boot acceptance cap. The caller sizes this cap; 1800 s is
    # twice the longest measured build (~890 s) on this host.
    build_timeout=${K705_BUILD_TIMEOUT:-1800}
    echo "k705: building profile 0.1.0-ufs ($arch), cap ${build_timeout}s"
    if ! (cd "$root" && timeout "$build_timeout" cargo xtask image --arch "$arch" \
            --profile 0.1.0-ufs --output "$esp") >"$out/image-build.log" 2>&1; then
        echo "k705: FAIL image build, log $out/image-build.log" >&2
        tail -n 20 "$out/image-build.log" >&2
        exit 1
    fi
elif [ ! -f "$esp" ] || [ ! -f "$disk" ]; then
    echo "k705: missing image pair: $esp or $disk" >&2
    echo "k705: build it first with --build under a larger outer cap, or run" >&2
    echo "k705: cargo xtask image --arch $arch --profile 0.1.0-ufs --output $esp" >&2
    exit 2
fi

[ -f "$esp" ] || { echo "k705: missing ESP $esp" >&2; exit 2; }
[ -f "$disk" ] || { echo "k705: missing root disk $disk" >&2; exit 2; }

for manifest in ssh-hostkeys sshd ssh-chmod; do
    if [ "$root/profiles/0.1.0-ufs.d/$manifest.service.manifest" -nt "$esp" ] ||
        [ "$root/profiles/0.1.0-ufs.d/$manifest.service.manifest" -nt "$disk" ]; then
        echo "k705: warning $manifest manifest is newer than the image pair; pass --build" >&2
    fi
done

cp "$disk" "$work"
status=0
timeout 480 python3 -u "$root/tests/fixtures/ssh-hostkeys/reboot_probe.py" \
    --root "$root" --esp "$esp" --disk "$work" --out "$out" \
    --arch "$arch" --accel "$accel" --smp "$smp" || status=$?
if [ "$status" -eq 124 ]; then
    echo "k705: FAIL timeout" >&2
fi
exit "$status"
