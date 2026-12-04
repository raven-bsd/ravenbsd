#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# pkgconf smoke: resolve a real .pc file's Cflags and Libs, including variable
# expansion, through the installed pkgconf and its shared library.
set -eu

export LD_LIBRARY_PATH="${LD_LIBRARY_PATH:+$LD_LIBRARY_PATH:}$PKG_ROOT/usr/lib"
export PKG_CONFIG_PATH="$PKG_ROOT"

cat > demo.pc <<'EOF'
prefix=/opt/k600/demo
Name: demo
Description: K600 smoke package
Version: 1.0
Cflags: -I${prefix}/include
Libs: -L${prefix}/lib -ldemo
EOF

usr/bin/pkgconf --cflags --libs demo
