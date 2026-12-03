#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# gzip group C test: compress a real file, decompress it and read the original
# bytes back.
set -eu

printf 'compress-me\n' > payload.txt
usr/bin/gzip -f payload.txt
[ -f payload.txt.gz ]
usr/bin/gzip -d -f payload.txt.gz
cat payload.txt
