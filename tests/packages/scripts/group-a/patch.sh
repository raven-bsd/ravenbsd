#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# patch group A test: apply a unified diff to a real file and read the result.
set -eu

printf 'one\ntwo\nthree\n' > file.txt
printf '%s\n' '--- file.txt.orig' '+++ file.txt' '@@ -1,3 +1,3 @@' ' one' '-two' '+TWO' ' three' > change.diff
usr/bin/patch -p0 < change.diff
cat file.txt
