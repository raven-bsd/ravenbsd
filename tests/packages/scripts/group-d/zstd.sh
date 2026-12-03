#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# zstd group-D test: compress a file, decompress it and read the original bytes.
# The build tree's installed directory is empty (see the report's deferred row);
# this script is the real operation the runner must attempt.
set -eu

printf 'zstd-compress-me\n' > payload.txt
usr/bin/zstd -f -q payload.txt
usr/bin/zstd -d -f -q payload.txt.zst
cat payload.txt
