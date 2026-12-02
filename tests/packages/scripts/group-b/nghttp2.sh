#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# nghttp2 installs the library, headers, man pages and the OCSP helper script,
# but not the nghttp/nghttpd/h2load programs that consume it. Record the
# installed artifact, then invoke the documented client program so the row
# carries the exact absence instead of a silent skip.
set -eu

echo "install-tree: $(ls usr/lib)"
usr/bin/nghttp --version
