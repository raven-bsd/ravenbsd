#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Run one command on a fresh pseudo-terminal and save its raw output.

The K702 colour contract applies to a terminal, so the test must give the
program a real tty on stdout. `pty.fork` allocates the pair, the child execs the
command with the caller's environment, and the parent records every byte until
the child's terminal closes.
"""

import os
import pty
import sys


def main() -> int:
    if len(sys.argv) < 3:
        print("usage: pty_run.py OUTPUT COMMAND [ARG ...]", file=sys.stderr)
        return 2
    output = sys.argv[1]
    argv = sys.argv[2:]
    pid, fd = pty.fork()
    if pid == 0:
        os.execvp(argv[0], argv)
    chunks = []
    while True:
        try:
            data = os.read(fd, 65536)
        except OSError:
            break
        if not data:
            break
        chunks.append(data)
    _, status = os.waitpid(pid, 0)
    with open(output, "wb") as handle:
        handle.write(b"".join(chunks))
    return os.waitstatus_to_exitcode(status)


if __name__ == "__main__":
    sys.exit(main())
