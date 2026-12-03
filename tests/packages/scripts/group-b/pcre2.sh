#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# pcre2 smoke: one PCRE2 pattern over a real file, printing only the match.
# The file reader keeps the test on pcre2grep's documented input path.
set -eu

printf 'alice@example.com\nbob_at_example\n' > input.txt
usr/bin/pcre2grep -o '[a-z]+@[a-z.]+' input.txt
