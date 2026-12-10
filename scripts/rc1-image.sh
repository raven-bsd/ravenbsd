#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-132: build the 0.1.0 RC1 extended UFS image from guest smoke evidence.
#
# The green set is the packages whose smoke rows passed in the six group result
# documents (K600-126..K600-131). A red package is deferred with its group ticket
# and never staged; a package a group document does not cover is only staged from
# the initial candidate file (`profiles/0.1.0-ufs-extended/initial-green.tsv`) and
# still has to pass the image's own installed smoke. The script builds the
# selected packages from the package input tree, merges their installed trees,
# refuses to build when the extended rootfs spec does not describe exactly that
# payload, then builds the image and writes `build/rc1/manifest.json`.
#
# Usage:
#   sh scripts/rc1-image.sh --stage [options]
#
#   --stage            build the green set, stage the payload and build the image
#   --no-build         reuse the package build tree (no package build step)
#   --no-image         stage the payload only (no image build)
#   --arch A           target architecture (default x86_64)
#   --packages DIR     package source input tree (default: find ravenbsd-packages)
#   --out DIR          package build tree (default build/rc1/packages)
#   --results DIR      libc-world result rows (default the K600-122 full-gate rows)
#   --jobs N           parallel package builds (default 3)
#   --seed-green FILE  initial green candidate file
#   --doas-src PATH    OpenDoas binary from the K600 package lane (default:
#                      ${K600_LANE_OUT:-/media/bo/Rustworx/work/k600-build}/<arch>/
#                      opendoas/dest/usr/bin/doas)
#   --candidate SHA    candidate recorded in the manifest
#
# Exit codes: 0 pass; 1 a builder rule failed (the message names the package,
# path or tree entry); 2 usage.

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
root=$(CDPATH= cd -- "$here/.." && pwd -P)
root_logical=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
gate=$root/tests/boot/0.1.0-ufs-extended-gate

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

if [ -n "${RAVEN_PRJMGMT:-}" ]; then
    prjmgmt=$RAVEN_PRJMGMT
else
    prjmgmt=$(find_prjmgmt "$root_logical" || find_prjmgmt "$root") || {
        echo "rc1: cannot locate ravenbsd-prjmgmt; set RAVEN_PRJMGMT" >&2
        exit 2
    }
fi

PYTHONDONTWRITEBYTECODE=1
export PYTHONDONTWRITEBYTECODE

exec python3 "$gate/rc1_image.py" \
    --root "$root" \
    --prjmgmt "$prjmgmt" \
    --results "${RC1_RESULTS:-build/rc1/results}" \
    --seed-green "$root/profiles/0.1.0-ufs-extended/initial-green.tsv" \
    --candidate "${RC1_CANDIDATE:-$(git -C "$root" rev-parse HEAD)}" \
    "$@"
