#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K702-GREP-COLOR acceptance: the host unit tests and the static user-program build.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

echo "grep-color-check: host unit tests"
cargo nextest run -p raven-grep

echo "grep-color-check: static build x86_64-unknown-none"
cargo build -p raven-grep --target x86_64-unknown-none

echo "grep-color-check: PASSED"
