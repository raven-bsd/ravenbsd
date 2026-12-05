#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# opensmtpd K600-133 test: validate a real smtpd.conf with the built daemon's
# own configuration check. The row's binaries need libz, libssl/libcrypto and
# libevent, which the dest tree does not carry; the config check is the
# functional path this row can define and the exact runtime gap is visible on
# the row when it runs in the guest.
set -eu

work=/tmp/k600-opensmtpd
rm -rf "$work"
mkdir -p "$work"
cat > "$work/smtpd.conf" <<'EOF'
listen on 127.0.0.1 port 2525
action "local" mbox
match from local for local action "local"
EOF

usr/sbin/smtpd -n -f "$work/smtpd.conf"
echo opensmtpd-config-ok
