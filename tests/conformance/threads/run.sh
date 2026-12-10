#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S960 wrapper for the existing S178 thread/futex conformance topic.  The topic itself owns the
# row table, mutations and QEMU boot; this file gives the ticket its stable acceptance entry
# point.  Arguments are passed through (`--phase mutation --mutation wake-one-extra`, ...).

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

exec python3 tests/conformance/threads/run.py --accel tcg --guest-timeout 120 "$@"
