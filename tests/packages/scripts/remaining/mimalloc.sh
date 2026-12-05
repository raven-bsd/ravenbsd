#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# mimalloc K600-133 test: the world row installs libmimalloc, the static
# archive and headers; it ships no executable, and the image userland is
# statically linked, so no guest process can load the allocator as a consumer.
# State the exact gap and fail the row instead of a false green.
set -eu

printf 'mimalloc: dest installs libmimalloc.so.3.0, libmimalloc.a and mimalloc.h\n'
printf 'mimalloc: the package has no executable and the image userland is statically linked\n'
exit 1
