#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# libjpeg-turbo group-F test: encode a real 1x1 RGB PPM to JPEG with cjpeg,
# decode it back with djpeg, and print the header of the decoded PPM.
set -eu

work=/tmp/k600-jpeg
rm -rf "$work"
mkdir -p "$work"
printf 'P6\n1 1\n255\n\377\000\000' > "$work/pixel.ppm"
[ -s "$work/pixel.ppm" ]

"$PKG_ROOT/usr/bin/cjpeg" -quality 90 -outfile "$work/pixel.jpg" "$work/pixel.ppm"
[ -s "$work/pixel.jpg" ]
"$PKG_ROOT/usr/bin/djpeg" -outfile "$work/back.ppm" "$work/pixel.jpg"
[ -s "$work/back.ppm" ]

head -c 2 "$work/back.ppm"
echo ""
