#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# lua smoke: compile a real chunk with luac, then run the compiled bytecode.
# Sorting, table access and string formatting exercise the interpreter and the
# compiler, not just the version string.
set -eu

printf '%s\n' 'local t = {3, 1, 2}' 'table.sort(t)' 'print(table.concat(t, ","))' > smoke.lua
usr/bin/luac -o smoke.luac smoke.lua
usr/bin/lua smoke.luac
