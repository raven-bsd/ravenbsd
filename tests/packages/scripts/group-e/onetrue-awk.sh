#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# onetrue-awk smoke: evaluate a real arithmetic program. This test is defined
# for the installed tree; the build produced no files, so staging reports the
# empty dest tree before the test can run.
set -eu

usr/bin/awk 'BEGIN { print 6 * 7 }'
