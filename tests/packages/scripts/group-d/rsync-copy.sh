#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# rsync group-D test: copy a real directory tree over the local rsync pipeline
# and read the transferred files back.
set -eu

mkdir -p src dst
printf 'one\n' > src/one.txt
printf 'two\n' > src/two.txt
usr/bin/rsync -a src/ dst/
cat dst/one.txt dst/two.txt
