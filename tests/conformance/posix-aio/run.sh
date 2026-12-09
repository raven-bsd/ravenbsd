#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S966 acceptance: refresh the generated libc sysroot, then run the shared conformance harness.
# The normal phase also exercises the inline controlled mutation; pass
# `--phase mutation --mutation stub-accepted` for the standalone mutation command.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

cargo xtask libc-pack --arch x86_64
exec python3 tests/conformance/harness/runner.py \
    --topic tests/conformance/posix-aio \
    --service posix-aio-conformance \
    "$@"
