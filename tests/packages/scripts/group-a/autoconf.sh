#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# autoconf group A test: run the installed autoconf entry point on a real
# configure.ac and read the generated configure script.
set -eu

printf 'AC_INIT([k600smoke],[1.0])\nAC_OUTPUT\n' > configure.ac
usr/bin/autoconf configure.ac
cat configure
