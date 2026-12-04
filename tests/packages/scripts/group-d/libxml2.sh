#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# libxml2 group-D test: parse a real document and evaluate an XPath count with
# the package's own xmllint. The installed subset carries the tool and its
# shared object only; the build tree also contains host Python bindings under a
# `media/` path that are not part of the package runtime.
set -eu

cat "$PKG_ROOT/usr/lib/libxml2.so.2.9.14" > /lib/libxml2.so.2.9.14
printf '<?xml version="1.0"?>\n<r><item id="a">1</item><item>2</item></r>\n' > doc.xml
usr/bin/xmllint --noout doc.xml
count=$(usr/bin/xmllint --xpath 'count(//item)' doc.xml)
echo "libxml2-count-$count"
