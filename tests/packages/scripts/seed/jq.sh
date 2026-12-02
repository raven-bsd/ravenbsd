#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# jq seed test: query and evaluate real JSON; the package's own shared
# libraries are staged beside it and found through LD_LIBRARY_PATH.
set -eu

export LD_LIBRARY_PATH="$PKG_ROOT/usr/lib"
printf '{"a":{"b":7}}\n' | usr/bin/jq -r '.a.b'
printf '5\n' | usr/bin/jq -n '2+3'
