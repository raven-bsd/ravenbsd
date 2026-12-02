#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# python3 smoke: a real interpreter run over a real file. The staged subset is
# the interpreter, libpython and the encodings package only; the test imports
# nothing beyond builtins, so it does not need the optional extension modules
# (which are built against libraries the base image does not carry).
set -eu

export PYTHONHOME="$PKG_ROOT/usr"
export LD_LIBRARY_PATH="${LD_LIBRARY_PATH:+$LD_LIBRARY_PATH:}$PKG_ROOT/usr/lib"
export PYTHONHASHSEED=0
export PYTHONDONTWRITEBYTECODE=1
printf '30\n10\n20\n' > numbers.txt
usr/bin/python3.13 -S -c 'rows = [int(n) for n in open("numbers.txt").read().split()]; print(",".join(str(n) for n in sorted(rows)))'
