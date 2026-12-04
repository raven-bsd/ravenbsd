#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# ninja group-D test: parse a real build.ninja, list its targets and print the
# dry-run command line. The graph is a real rule with a real output; `-n` keeps
# the test from spawning a shell (the image ships no /bin/sh) while still
# exercising ninja's parser, dependency resolution and command evaluation.
set -eu

cat > build.ninja <<'EOF'
rule say
  command = /bin/brush -c "echo ninja-ok"
build out.txt: say
EOF
usr/bin/ninja -t targets all
usr/bin/ninja -n -v
echo ninja-graph-ok
