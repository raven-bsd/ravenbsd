#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# bzip2 group C test: compress a real file, remove the original, decompress it
# and read the bytes back. The tree is empty on this build, so the runner stops
# at staging with the exact empty-dest error before this script is reached.
set -eu

printf 'alpha\nbeta\ngamma\n' > input.txt
usr/bin/bzip2 -k -f input.txt
[ -f input.txt.bz2 ]
rm -f input.txt
usr/bin/bzip2 -d -f input.txt.bz2
cat input.txt
