#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# curl group A test: fetch a real file through the built libcurl. The staged
# curl is dynamically linked, so the test first states an absent runtime
# dependency exactly instead of returning a bare loader exit.
set -eu

export LD_LIBRARY_PATH="${LD_LIBRARY_PATH:+$LD_LIBRARY_PATH:}$PKG_ROOT/usr/lib"
for lib in libz.so.1 libssl.so.3 libcrypto.so.3; do
    if [ ! -e "/lib/$lib" ] && [ ! -e "/usr/lib/$lib" ]; then
        printf 'missing-runtime: %s\n' "$lib"
        exit 1
    fi
done
usr/bin/curl -sS -o /tmp/k600-curl.out file:///etc/passwd
test -s /tmp/k600-curl.out
printf 'curl-fetched %s\n' "$(wc -c < /tmp/k600-curl.out)"
