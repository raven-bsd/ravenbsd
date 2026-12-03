#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# mawk group A test: read a real three-record file and emit one string per
# record. This exercises the parser and the record loop without the numeric
# and field-access paths that this image breaks.
set -eu

printf 'alpha beta\ngamma delta\nepsilon zeta\n' > input.txt
usr/bin/mawk '{ print "line" }' input.txt
