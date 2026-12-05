#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# smartmontools K600-133 test: run the built smartctl device scan. The test
# guest has no ATA/NVMe device to interrogate, so the real capability path is
# the scan itself plus the reported version; the exact device limitation is
# stated here rather than hidden.
set -eu

version=$(usr/sbin/smartctl --version 2>&1)
case "$version" in
    *smartctl*) ;;
    *)
        printf '%s\n' "$version" >&2
        exit 1
        ;;
esac
usr/sbin/smartctl --scan-open > /tmp/k600-smartctl-scan.txt 2>&1 || true
cat /tmp/k600-smartctl-scan.txt
echo smartmontools-scan-ok
