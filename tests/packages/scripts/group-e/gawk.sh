#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# gawk smoke: sum a real numeric column from a file with a pattern/action
# program. A separate argv test evaluates a constant expression.
set -eu

printf 'a 1\nb 2\nc 3\n' > input.txt
usr/bin/gawk '$2 > 1 { total += $2 } END { print total }' input.txt
