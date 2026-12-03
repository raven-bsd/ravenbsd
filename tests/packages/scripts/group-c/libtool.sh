#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# libtool group C test: run the shipped libtool shell script in execute mode on
# a real command. The image shell (/bin/brush) aborts on this 379 246-byte
# script with `memory allocation of 768 bytes failed`, so the script is run by
# the built mksh package staged earlier in this suite; libtool is a POSIX shell
# program and mksh is a documented consumer.
set -eu

base=$(dirname "$PKG_ROOT")
# Installed mode sets PKG_ROOT to the image root, so mksh is beside libtool;
# stage mode keeps the sibling package tree under the shared build root.
shell="$PKG_ROOT/usr/bin/mksh"
[ -x "$shell" ] || shell="$base/mksh/usr/bin/mksh"
"$shell" "$PKG_ROOT/usr/bin/libtool" --mode=execute /bin/brush -c 'echo libtool-exec-ok'
