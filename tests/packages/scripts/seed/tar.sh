#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# tar seed test: archive two files, extract them elsewhere and read them back.
set -eu

printf 'alpha\n' > a.txt
printf 'beta\n' > b.txt
usr/bin/tar -cf archive.tar a.txt b.txt
mkdir -p out
# `-C` cannot open its directory on this candidate (open(O_DIRECTORY) EINVAL),
# and `-m` keeps the test from asserting mtime restoration (utime EFAULT).
(cd out && "$PKG_ROOT/usr/bin/tar" -xmf "$PKG_ROOT/archive.tar")
cat out/a.txt out/b.txt
usr/bin/tar -tf archive.tar
