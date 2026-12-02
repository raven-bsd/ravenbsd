#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# gmp group A test: the world row installs only the shared library and header;
# upstream ships no application. The image userland is statically linked, so no
# guest process can load the library as a consumer. State that exact gap and
# fail the row instead of reporting a green check that exercises nothing.
set -eu

printf 'gmp: dest installs only usr/lib/libgmp.so.10.5.0 and usr/include/gmp.h\n'
printf 'gmp: the package has no executable and the image userland is statically linked\n'
exit 1
