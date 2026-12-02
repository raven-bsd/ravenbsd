#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# ncurses smoke: compile a real terminfo source with tic and dump the compiled
# entry back with infocmp through the staged libtinfo. No system terminfo
# database is needed or present in the guest.
set -eu

export LD_LIBRARY_PATH="${LD_LIBRARY_PATH:+$LD_LIBRARY_PATH:}$PKG_ROOT/usr/lib"

cat > k600src <<'EOF'
k600test|K600 smoke terminal,
	cols#80, lines#24, colors#8,
	clear=\E[H\E[J, sgr0=\E[0m,
EOF

mkdir -p terminfo
usr/bin/tic -x -o terminfo k600src
TERMINFO="$PKG_ROOT/terminfo" usr/bin/infocmp k600test
