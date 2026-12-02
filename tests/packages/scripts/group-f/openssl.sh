#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# openssl group-F test: digest a real file with SHA-256 and compare the exact
# published digest of the bytes `abc`.
set -eu

work=/tmp/k600-openssl
rm -rf "$work"
mkdir -p "$work"
printf 'abc' > "$work/abc.txt"

digest=$("$PKG_ROOT/usr/bin/openssl" dgst -sha256 "$work/abc.txt")
case "$digest" in
    *ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad*) ;;
    *)
        echo "unexpected digest: $digest" >&2
        exit 1
        ;;
esac
echo "$digest"
