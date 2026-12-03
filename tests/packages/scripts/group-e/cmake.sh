#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# cmake smoke: run script mode over a real CMake script that writes and reads a
# file. Only builtin file()/message() commands are used, so the installed binary
# is the whole required subset (the module tree is not needed for -P).
set -eu

cat > build-script.cmake <<'EOF'
file(WRITE "${CMAKE_CURRENT_LIST_DIR}/cmake-output.txt" "cmake-ok\n")
file(READ "${CMAKE_CURRENT_LIST_DIR}/cmake-output.txt" body)
message("${body}")
EOF

usr/bin/cmake -P build-script.cmake
