#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# tree smoke: list a real directory tree. This test is defined for the installed
# tree; the build produced no files, so staging reports the empty dest tree
# before the test can run.
set -eu

usr/bin/tree -a .
