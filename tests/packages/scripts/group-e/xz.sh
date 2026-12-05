#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# xz smoke: compress a real file, decompress it and read the original bytes.
set -eu

export LD_LIBRARY_PATH="${LD_LIBRARY_PATH:+$LD_LIBRARY_PATH:}$PKG_ROOT/usr/lib"

printf 'xz-roundtrip\n' > payload.txt
usr/bin/xz -f -k payload.txt
[ -f payload.txt.xz ]
usr/bin/xz -d -f -k payload.txt.xz
cat payload.txt
