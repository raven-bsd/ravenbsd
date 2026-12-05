#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# ldns K600-133 test: the world row installs the library and headers only; the
# upstream drill client is not built and no C consumer exists in this image.
# The package's own ldns-config reports the installed version and link flags,
# which is the capability check this row can exercise.
set -eu

version=$(/bin/brush usr/bin/ldns-config --version)
[ "$version" = "1.8.4" ] || {
    echo "unexpected ldns version: $version" >&2
    exit 1
}
libs=$(/bin/brush usr/bin/ldns-config --libs)
case "$libs" in
    *-lldns*) ;;
    *)
        echo "ldns-config does not report the library: $libs" >&2
        exit 1
        ;;
esac
echo ldns-config-ok
