#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
set -eu
cd "$(dirname "$0")/.."
exec cargo run -q --locked -p xtask -- distribution inventory "$@"
