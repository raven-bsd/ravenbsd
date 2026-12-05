#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# libev K600-133 test: the world row installs only libev.so and headers; it
# ships no executable and the image userland is statically linked, so no guest
# process can load the library as a consumer. State the exact gap and fail the
# row instead of reporting a green check that exercises nothing.
set -eu

printf 'libev: dest installs only usr/lib/libev.so.4.0.0 and the ev.h headers\n'
printf 'libev: the package has no executable and the image userland is statically linked\n'
exit 1
