#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# ruby smoke: read a real file and evaluate a core-language expression. Only
# the interpreter, libruby and the two startup encoding tables are staged.
set -eu

export LD_LIBRARY_PATH="${LD_LIBRARY_PATH:+$LD_LIBRARY_PATH:}$PKG_ROOT/usr/lib"

cat > values.txt <<'EOF'
3
4
5
EOF

usr/bin/ruby -e 'puts File.readlines(ARGV[0]).map(&:to_i).sum' values.txt
