#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Stand-in QEMU for the S85i boot-gate mutation check.

Binds the Unix serial socket passed by measure.py and writes one crafted serial stream. It
never boots anything. `run.sh --mutation` uses it to prove the gate rejects a login marker
without a kernel, a forged timestamp and a slow kernel startup instead of certifying itself.
"""

import argparse
import os
import socket
import sys
import time


def parse_args(argv):
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--scenario",
        required=True,
        choices=("marker-only", "fixed-timestamp", "slow-kernel-start", "slow-complete-login"),
    )
    parser.add_argument("--serial", required=True, help="QEMU serial value from @SERIAL@")
    return parser.parse_args(argv)


def main(argv):
    args = parse_args(argv)
    if not args.serial.startswith("unix:"):
        print(f"fake-qemu: unexpected serial backend: {args.serial}", file=sys.stderr)
        return 2
    path = args.serial[len("unix:") :].split(",", 1)[0]
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass

    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    server.bind(path)
    server.listen(1)
    connection, _ = server.accept()
    try:
        if args.scenario == "marker-only":
            connection.sendall(b"Welcome to RavenBSD\nlogin: ")
        else:
            connection.sendall(b"loader: RavenBSD loader 0.1 (x86_64)\n")
            if args.scenario == "slow-kernel-start":
                time.sleep(1.2)
            connection.sendall(b"RavenBSD kernel 0.1 (x86_64) deadbeef 2026-12-02\n")
            if args.scenario == "fixed-timestamp":
                connection.sendall(b"boot_ms=1\n")
                time.sleep(5.2)
            connection.sendall(b"login: ")
            time.sleep(0.1)
            connection.sendall(b"Password: ")
            if args.scenario == "slow-complete-login":
                time.sleep(5.2)
            else:
                time.sleep(0.1)
            connection.sendall(b"raven# ")
        time.sleep(0.2)
    finally:
        connection.close()
        server.close()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
