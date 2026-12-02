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
#   --candidate SHA    candidate recorded in the manifest
#
# Exit codes: 0 pass; 1 a builder rule failed (the message names the package,
# path or tree entry); 2 usage.

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
root=$(CDPATH= cd -- "$here/.." && pwd -P)
gate=$root/tests/boot/0.1.0-ufs-extended-gate

PYTHONDONTWRITEBYTECODE=1
export PYTHONDONTWRITEBYTECODE

exec python3 "$gate/rc1_image.py" \
    --root "$root" \
    --results "${RC1_RESULTS:-build/rc1/results}" \
    --seed-green "$root/profiles/0.1.0-ufs-extended/initial-green.tsv" \
    --candidate "${RC1_CANDIDATE:-$(git -C "$root" rev-parse HEAD)}" \
    "$@"
