#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# brotli smoke: compress a real text payload, re-test the stream with the
# decoder's integrity check, then decompress it and compare the bytes. The
# binary has no RUNPATH, and the guest loader resolves shared objects only
# from /lib (LD_LIBRARY_PATH and /usr/lib are not searched), so the package's
# own objects are copied there under the SONAME the binary requests.
set -eu

for name in libbrotlicommon libbrotlidec libbrotlienc; do
    cat "usr/lib/$name.so.1.1.0" > "/lib/$name.so.1"
done
printf 'RavenBSD brotli smoke: the quick brown fox jumps over the lazy dog\n' > input.txt
usr/bin/brotli -f -q 5 -o input.br input.txt
usr/bin/brotli -t input.br
usr/bin/brotli -d -f -o output.txt input.br
[ "$(cat input.txt)" = "$(cat output.txt)" ]
echo "brotli-ok"
