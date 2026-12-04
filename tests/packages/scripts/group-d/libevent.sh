#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# libevent group-D test: libevent installs no command-line tool. Its only
# executable entry is the upstream RPC code generator, which turns a real RPC
# definition into C source; the event library itself needs a compiled consumer
# and the guest image ships no compiler.
set -eu

cat > k600.rpc <<'EOF'
struct vector {
    int x;
    int y;
};
struct pair {
    struct vector first;
    struct vector second;
};
EOF
usr/bin/event_rpcgen.py k600.rpc
echo libevent-rpcgen-ok
