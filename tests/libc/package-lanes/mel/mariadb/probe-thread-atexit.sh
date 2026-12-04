#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Prove the target C++ ABI's thread_local destructor registration: a
# thread_local object with a non-trivial destructor makes the compiler emit a
# reference to __cxa_thread_atexit, which the C++ runtime forwards to libc.
#
# Usage: sh probe-thread-atexit.sh OUT
#        OUT is a libc-world --out directory whose x86-64 driver was generated.

set -eu

if [ "$#" -ne 1 ]; then
    echo "usage: $0 OUT" >&2
    exit 2
fi

out=$1
driver=$out/x86_64/bin/raven-c++
if [ ! -x "$driver" ]; then
    echo "probe-thread-atexit: missing $driver; build a package first" >&2
    exit 2
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/k600-atexit.XXXXXX")
trap 'rm -rf "$work"' EXIT INT TERM

cat > "$work/probe.cc" <<'EOF'
#include <mutex>

struct waiter
{
    std::mutex lock;
};

static thread_local waiter local_waiter;

int main()
{
    (void)local_waiter;
    return 0;
}
EOF

if "$driver" -o "$work/probe" "$work/probe.cc" > "$work/link.log" 2>&1; then
    echo "probe-thread-atexit: linked"
else
    cat "$work/link.log" >&2
    echo "probe-thread-atexit: link failed" >&2
    exit 1
fi
