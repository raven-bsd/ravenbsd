#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# libdeflate smoke: gzip-format round trip with the package's own compressor.
# The install tree hard-links libdeflate-gunzip to libdeflate-gzip; the guest
# filesystem cannot create that hard link during extraction, so the one binary
# is staged and decompression is selected with its documented -d option.
set -eu

printf 'libdeflate roundtrip payload 0123456789\n' > input.txt
usr/bin/libdeflate-gzip -c -6 input.txt > input.txt.gz
usr/bin/libdeflate-gzip -t input.txt.gz
usr/bin/libdeflate-gzip -d -c input.txt.gz > output.txt
[ "$(cat input.txt)" = "$(cat output.txt)" ]
echo "libdeflate-ok"
