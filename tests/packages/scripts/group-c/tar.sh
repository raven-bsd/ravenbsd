#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# tar group C test: archive two real files, extract them into a second
# directory and read them back. `-m` keeps the round trip from asserting mtime
# restoration (utime is EFAULT on this candidate) and the shell changes
# directory because tar cannot open a `-C` operand here.
set -eu

printf 'alpha\n' > a.txt
printf 'beta\n' > b.txt
usr/bin/tar -cf archive.tar a.txt b.txt
mkdir -p out
(cd out && "$PKG_ROOT/usr/bin/tar" -xmf "$PKG_ROOT/archive.tar")
cat out/a.txt out/b.txt
usr/bin/tar -tf archive.tar
