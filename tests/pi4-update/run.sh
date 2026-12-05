#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Pi 4 update/rollback gate. Every update runs on a disposable copy of the
# 0.1.0 image; the source image is only ever read and hashed.
#
# Usage: sh tests/pi4-update/run.sh [-i IMAGE] [--case NAME] [--evidence-dir DIR]

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd -P)
cd "$root"
export PYTHONDONTWRITEBYTECODE=1
exec python3 "$root/tests/pi4-update/run.py" "$@"
