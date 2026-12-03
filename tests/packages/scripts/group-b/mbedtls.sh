#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# mbedtls smoke: SHA-256 of the FIPS 180-4 "abc" vector through the package's
# own message-digest layer and file reader. The expected digest is the
# published known answer, not an output copied from this run.
set -eu

printf 'abc' > abc.txt
sum=$(usr/bin/generic_sum SHA256 abc.txt)
case "$sum" in
    ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad*)
        echo "mbedtls-ok"
        ;;
    *)
        echo "unexpected SHA-256: $sum" >&2
        exit 1
        ;;
esac
