#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# libarchive group A test: read a real file through the built bsdcat. The
# staged bsdcat is dynamically linked, so absent runtime libraries are stated
# exactly before the read.
set -eu

for lib in libz.so.1 liblzma.so.5; do
    if [ ! -e "/lib/$lib" ] && [ ! -e "/usr/lib/$lib" ]; then
        printf 'missing-runtime: %s\n' "$lib"
        exit 1
    fi
done
printf 'archive-payload\n' > input.txt
usr/bin/bsdcat input.txt
