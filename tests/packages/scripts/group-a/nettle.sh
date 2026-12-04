#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# nettle group A test: hash the NIST "abc" vector with the built nettle-hash.
# The package's shared library is staged beside it and found through
# LD_LIBRARY_PATH, so this also proves the second-level loader path.
set -eu

export LD_LIBRARY_PATH="${LD_LIBRARY_PATH:+$LD_LIBRARY_PATH:}$PKG_ROOT/usr/lib"
printf 'abc' > input.txt
usr/bin/nettle-hash -a sha256 input.txt
