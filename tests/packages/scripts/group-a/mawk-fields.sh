#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# mawk group A test: parse a real two-field file and rewrite each record as
# strings. This exercises the parser, the field splitter and string output.
set -eu

printf 'alpha 2\nbeta 3\ngamma 5\n' > input.txt
usr/bin/mawk '{ print $1 "=" $2 }' input.txt
