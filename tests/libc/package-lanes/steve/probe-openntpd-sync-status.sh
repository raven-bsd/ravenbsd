#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Acceptance probe for the openntpd native-adjfreq build: src/ntpd.c must carry
# the update_time_sync_status() definition, and the built ntpd must export it
# (the missing-symbol link failure must not return).
#
# Usage: sh tests/libc/package-lanes/steve/probe-openntpd-sync-status.sh

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
out=${K600_LANE_OUT:-/media/bo/Rustworx/work/k600-build}
ntpd=$out/x86_64/openntpd/dest/usr/sbin/ntpd

[ -x "$ntpd" ] || {
    echo "openntpd probe: $ntpd is not installed" >&2
    exit 1
}

nm "$ntpd" | grep -Eq '^[0-9a-f]+ T update_time_sync_status$' || {
    echo "openntpd probe: update_time_sync_status is not defined in ntpd" >&2
    exit 1
}

grep -q 'update_time_sync_status(int synced)' \
    "$root/tools/libc-world/patches/openntpd/0001-provide-the-time-sync-status-hook-with-native-adjfreq.patch" || {
    echo "openntpd probe: the sync-status patch is missing" >&2
    exit 1
}

echo "openntpd sync-status probe: ok"
