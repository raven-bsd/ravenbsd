#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# ninja seed test: parse a real build.ninja graph and list its targets.
set -eu

mkdir -p graph
printf 'rule r\n  command = true\nbuild out: r in\ndefault out\n' > graph/build.ninja
usr/bin/ninja -C graph -t targets all
