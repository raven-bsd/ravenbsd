#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Injected-stall QEMU stand-in for the aarch64 soak `--check` selftest.

It serves the serial socket measure.py expects, prints the loader, kernel and login markers,
and then stalls before the password challenge and the brush prompt. The driver must reject this
stream, proving that a login line alone is not a passing aarch64 boot. It never boots QEMU.
"""

import os
import socket
import sys
import time

LOADER = b"loader: RavenBSD loader 0.1 (injected stall)\n"
KERNEL = b"RavenBSD kernel 0.1 (injected stall) S861\n"
LOGIN = b"login: "


def serial_path(argv):
    index = 0
    while index < len(argv):
        arg = argv[index]
        if arg == "-serial" and index + 1 < len(argv):
            return argv[index + 1]
        if arg.startswith("-serial="):
            return arg.split("=", 1)[1]
        index += 1
    return None


def main(argv):
    serial = serial_path(argv)
    if not serial or not serial.startswith("unix:"):
        print("stall_qemu: missing -serial unix:... argument", file=sys.stderr)
        return 2
    path = serial[len("unix:"):].split(",", 1)[0]
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass
    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    server.bind(path)
    server.listen(1)
    try:
        connection, _ = server.accept()
        try:
            connection.sendall(LOADER + KERNEL + LOGIN)
            connection.settimeout(0.2)
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                try:
                    if not connection.recv(4096):
                        break
                except socket.timeout:
                    continue
                except OSError:
                    break
        finally:
            connection.close()
    finally:
        server.close()
        try:
            os.unlink(path)
        except FileNotFoundError:
            pass
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
