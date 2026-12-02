#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# grep smoke: count the matching lines of a real file. The package binary is
# staged under its release prefix; the test supplies a file rather than a pipe
# so the count exercises grep's file reader.
set -eu

printf 'alpha\nbeta\ngamma\n' > input.txt
usr/bin/grep -c '^b' input.txt
