#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# expat group-D test: validate a well-formed XML file with the package's own
# xmlwf. The candidate image has no /usr/lib, so the package's shared object is
# installed in the loader's default directory (/lib) first.
set -eu

cat "$PKG_ROOT/usr/lib/libexpat.so.1" > /lib/libexpat.so.1
printf '<?xml version="1.0"?>\n<r><i id="a">1</i><i>2</i></r>\n' > ok.xml
usr/bin/xmlwf ok.xml
echo expat-wellformed-ok
