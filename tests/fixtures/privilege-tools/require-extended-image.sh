#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-RELEASE-SU-DOAS: the extended privilege qtest boots the RC1 extended image pair
# built by `scripts/rc1-image.sh`; it does not rebuild the 76-package payload. Refuse
# early, with the exact command, when that pair is missing.

set -eu

esp=${1:-build/rc1/x86_64/0.1.0-ufs-extended-esp.img}
disk=${2:-build/x86_64/0.1.0-ufs-extended-root.img}

missing=
for path in "$esp" "$disk"; do
    if [ ! -f "$path" ]; then
        missing="$missing $path"
    fi
done
if [ -n "$missing" ]; then
    echo "privilege-tools: missing the RC1 extended image:$missing" >&2
    echo "privilege-tools: build it with \`sh scripts/rc1-image.sh --stage --arch x86_64\`" >&2
    exit 1
fi
