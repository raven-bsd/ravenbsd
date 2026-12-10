#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S970 signal-matrix acceptance: build the S959 probe, boot it as `/init`, run every matrix cell
# and the controlled mutation sections, then print the guest rows from the serial log. The
# `signal-matrix-live` case is the S970 gate: unlike the S959 case it requires the four
# `posix_spawn` live-state cells to PASS, because the child start path now applies the spawn
# attribute page.
#
# Usage: sh tests/conformance/signals/run.sh

set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"

timeout 300 sh tests/qtest/fixtures/signal-matrix/build.sh

rc=0
timeout 600 cargo xtask qtest --case tests/conformance/signals/signal-matrix-live.toml \
    --arch x86_64 --no-pre || rc=$?

log=build/qtest/signal-matrix-live.log
if [ -f "$log" ]; then
    grep -E '^(CONFORM|CONFORM-MUTATION)' "$log" || true
fi

exit "$rc"
