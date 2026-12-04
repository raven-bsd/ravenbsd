#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# socat smoke: one unidirectional copy through the package's documented FILE
# address pair, comparing the bytes that arrived. This is the smallest real
# data-transfer operation the tool performs and it does not need a peer
# service.
set -eu

printf 'socat-real-input\n' > sent.txt
usr/bin/socat1 -u FILE:sent.txt FILE:copy.txt
[ "$(cat sent.txt)" = "$(cat copy.txt)" ]
echo "socat-ok"
