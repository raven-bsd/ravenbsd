#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# coreutils seed test: sort a real file.
set -eu

printf 'b\na\n' > input.txt
usr/bin/sort input.txt
