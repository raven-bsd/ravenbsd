#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S959 signal-matrix acceptance: build the probe, boot it as `/init`, run every matrix cell and
# the controlled mutation sections, then print the guest rows from the serial log.
#
# Usage: sh tests/conformance/signals/run.sh

set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"

timeout 300 sh tests/qtest/fixtures/signal-matrix/build.sh

rc=0
timeout 600 cargo xtask qtest --case signal-matrix --arch x86_64 --no-pre || rc=$?

log=build/qtest/signal-matrix.log
if [ -f "$log" ]; then
    grep -E '^(CONFORM|CONFORM-MUTATION)' "$log" || true
fi

exit "$rc"
