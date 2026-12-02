#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# zip group A test: the row ran make with no target, so no zip program was
# installed. State that exact gap and fail the row; the runner records the
# empty-dest staging error before this test can run.
set -eu

printf 'zip: dest is empty; the row ran make with no target and installed no zip binary\n'
exit 1
