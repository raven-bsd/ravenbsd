#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# snappy group A test: the world row installs only libsnappy and headers; it
# builds with -DSNAPPY_BUILD_TESTS=OFF and ships no application. The library
# also needs libc++/libcxxrt, which are absent from the image. State that exact
# gap and fail the row instead of a false green.
set -eu

printf 'snappy: dest installs only usr/lib/libsnappy.so.1.2.2 and headers\n'
printf 'snappy: runtime libc++.so.1 and libcxxrt.so.1 are absent from /lib and /usr/lib\n'
printf 'snappy: no executable exists and the image userland is statically linked\n'
exit 1
