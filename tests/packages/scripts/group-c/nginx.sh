#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# nginx group C test: parse a real configuration that defines an HTTP listener
# and a content handler. `-t` is a real config parse and file open, not a
# version probe. The dependency probe names the shared libraries the staged
# binary declares when the loader refuses it.
set -eu

printf 'error_log stderr;\nevents { worker_connections 64; }\nhttp { server { listen 127.0.0.1:18080; server_name localhost; location / { return 200 "nginx-ok"; } } }\n' > nginx.conf
status=0
usr/sbin/nginx -t -p "$PKG_ROOT" -c "$PKG_ROOT/nginx.conf" || status=$?
echo "nginx-exit=$status"
for lib in libpcre2-8.so.0 libssl.so.3 libcrypto.so.3 libz.so.1; do
    if [ -e "/lib/$lib" ] || [ -e "/usr/lib/$lib" ] || [ -e "$PKG_ROOT/usr/lib/$lib" ]; then
        echo "present $lib"
    else
        echo "missing $lib"
    fi
done
exit "$status"
