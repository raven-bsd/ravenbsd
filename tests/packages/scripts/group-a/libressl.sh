#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# libressl group A test: the world row builds the libraries with
# -DLIBRESSL_APPS=OFF, so dest has no openssl application. The image userland is
# statically linked, so no guest process can load libcrypto/libssl/libtls as a
# consumer. State that exact gap and fail the row instead of a false green.
set -eu

printf 'libressl: dest installs usr/lib/libcrypto.so.53, libssl.so.56 and libtls.so.29 only\n'
printf 'libressl: -DLIBRESSL_APPS=OFF builds no openssl application to exercise them\n'
printf 'libressl: the image userland is statically linked, so no consumer can load the libraries\n'
exit 1
