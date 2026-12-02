#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-149 group C installed-mode libtool test. The group-C script derives the
# mksh consumer from `dirname "$PKG_ROOT"`, which is the staged build tree in
# stage mode and the image root `/` in installed mode. The image installs both
# programs under /usr/bin, so this variant runs the same execute-mode test on
# the installed paths. The image shell aborts on the 379 246-byte libtool
# script with `memory allocation of 768 bytes failed`, so mksh runs it, as in
# group C; libtool is a POSIX shell program and mksh is a documented consumer.
set -eu

/usr/bin/mksh /usr/bin/libtool --mode=execute /bin/brush -c 'echo libtool-exec-ok'
