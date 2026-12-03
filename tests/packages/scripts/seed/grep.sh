#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# grep seed test: count the matching lines of a real file.
set -eu

printf 'aa\nb1\nb2\n' > input.txt
usr/bin/grep -c '^b' input.txt
