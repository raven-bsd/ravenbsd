#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# mawk group A test: sum a real field column and print the numeric result.
# This is the numeric-output path; the lead image returns sum=0 and every
# numeric conversion prints 1, so the row records that exact libc defect.
set -eu

printf 'alpha 2\nbeta 3\ngamma 5\n' > input.txt
usr/bin/mawk '{ sum += $2 } END { printf "sum=%d\n", sum }' input.txt
