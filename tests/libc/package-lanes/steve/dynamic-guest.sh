#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-122 dynamic guest matrix wrapper.
#
# Usage: sh tests/libc/package-lanes/steve/dynamic-guest.sh --results <dir> [options]
#
# `--results` is the libc-world results directory (it holds x86_64/<row>.json).
# The guest artifacts default to <results>/guest.  The image and ESP default to
# this checkout's x86_64 0.1.0-ufs build; override with RAVEN_K600_ESP and
# RAVEN_K600_DISK.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
esp=${RAVEN_K600_ESP:-$root/build/x86_64/ravenbsd-x86_64.img}
disk=${RAVEN_K600_DISK:-$root/build/x86_64/0.1.0-ufs-root.img}

if [ ! -f "$esp" ]; then
    echo "dynamic-guest: missing ESP $esp" >&2
    exit 2
fi
if [ ! -f "$disk" ]; then
    echo "dynamic-guest: missing root disk $disk" >&2
    exit 2
fi

exec python3 "$root/tests/libc/package-lanes/steve/dynamic_guest.py" \
    --esp "$esp" \
    --disk "$disk" \
    "$@"
