#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Run the S172/S962 descriptor rows through the fd-socket-descriptors qtest. The case pre step
# builds the probe against the current ravenlibc archive and overlays the one-shot service.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

exec cargo xtask qtest --case tests/qtest/cases/fd-socket-descriptors.toml
