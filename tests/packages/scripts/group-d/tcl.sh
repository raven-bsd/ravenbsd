#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# tcl group-D test: evaluate a real Tcl script with the package's own
# interpreter. tclsh needs its script library, which is staged beside the
# interpreter, so TCL_LIBRARY names the staged tree.
set -eu

cat "$PKG_ROOT/usr/lib/libtcl8.6.so" > /lib/libtcl8.6.so
export TCL_LIBRARY="$PKG_ROOT/usr/lib/tcl8.6"
printf 'puts "tcl-[expr {6*7}]"\n' > k600.tcl
usr/bin/tclsh8.6 k600.tcl
