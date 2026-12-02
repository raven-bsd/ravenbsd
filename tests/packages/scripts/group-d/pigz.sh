#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# pigz group-D test: compress a file, decompress it and read the original bytes.
# The build tree's installed directory is empty (see the report's deferred row);
# this script is the real operation the runner must attempt.
set -eu

printf 'pigz-compress-me\n' > payload.txt
usr/bin/pigz -k payload.txt
usr/bin/pigz -d -f payload.txt.gz
cat payload.txt
