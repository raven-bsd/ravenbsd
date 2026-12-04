#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# lmdb group A test: load a small print-format dump with the package's own
# mdb_load, then read the environment statistics with mdb_stat. The build log
# shows both tools compiled; the row's install step produced no dest artifact,
# so staging reports the missing tree before this test can run.
set -eu

printf 'VERSION=3\nformat=print\ntype=btree\nmapsize=10485760\nmaxreaders=126\nHEADER=END\n k\n v\nDATA=END\n' > dump.txt
usr/bin/mdb_load -f dump.txt data.mdb
usr/bin/mdb_stat -e data.mdb
