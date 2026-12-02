#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# lzip smoke: compress a real file, decompress it and read the original bytes.
set -eu

export LD_LIBRARY_PATH="${LD_LIBRARY_PATH:+$LD_LIBRARY_PATH:}$PKG_ROOT/usr/lib"

printf 'lzip-roundtrip\n' > payload.txt
usr/bin/lzip -k payload.txt
[ -f payload.txt.lz ]
usr/bin/lzip -d -k -f payload.txt.lz
cat payload.txt
