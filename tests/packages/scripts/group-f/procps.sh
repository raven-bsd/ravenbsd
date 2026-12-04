#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# procps-ng group-F test: print the memory summary and the process table of the
# running guest through the package's own libproc2.
set -eu

"$PKG_ROOT/usr/bin/free"
"$PKG_ROOT/usr/bin/ps" -e -o pid,comm
