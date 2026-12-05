#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Deterministic serial stand-in for the S868 soak-readiness dry run.

It speaks the serial contract of a soak guest booted by
``tests/fixtures/soak/soak_driver.py``: login prompt, root password, root prompt, the
brush workload command, then one line group per soak cycle.  ``scripts/soak-readiness.sh``
selects it to exercise start, heartbeat capture, stall detection and clean stop without a
release image build or a product boot.  The owner 24 h run always uses the real
``qemu-system-x86_64`` through ``scripts/soak.sh``.

Configuration is read from the environment so the shipped soak driver can start it as a
plain executable:

  SOAK_FAKE_QEMU_MODE          normal | stall (default normal)
  SOAK_FAKE_QEMU_CYCLES        expected cycle count (required)
  SOAK_FAKE_QEMU_INTERVAL      seconds between cycles (default 1)
  SOAK_FAKE_QEMU_STALL_AFTER   cycle after which to fall silent in stall mode (default 1)
  SOAK_FAKE_QEMU_STALL_SILENCE seconds to stay silent before exiting in stall mode (default 30)
  SOAK_FAKE_QEMU_PIDFILE       file that receives this process id (optional)
"""

import os
import signal
import sys
import time
from pathlib import Path


def emit(text):
    sys.stdout.write(text)
    sys.stdout.flush()


def read_line():
    return sys.stdin.readline()


def fail(message):
    sys.stderr.write(f"fake-qemu: {message}\n")
    sys.stderr.flush()
    return 2


def main():
    mode = os.environ.get("SOAK_FAKE_QEMU_MODE", "normal")
    if mode not in ("normal", "stall"):
        return fail(f"unknown SOAK_FAKE_QEMU_MODE: {mode}")
    try:
        cycles = int(os.environ["SOAK_FAKE_QEMU_CYCLES"])
        interval = float(os.environ.get("SOAK_FAKE_QEMU_INTERVAL", "1"))
        stall_after = int(os.environ.get("SOAK_FAKE_QEMU_STALL_AFTER", "1"))
        silence = float(os.environ.get("SOAK_FAKE_QEMU_STALL_SILENCE", "30"))
    except (KeyError, ValueError) as error:
        return fail(f"invalid configuration: {error}")
    if cycles < 1 or interval <= 0 or stall_after < 0 or silence <= 0:
        return fail("cycles, interval, stall_after and silence must be positive")

    pidfile = os.environ.get("SOAK_FAKE_QEMU_PIDFILE")
    if pidfile:
        Path(pidfile).write_text(f"{os.getpid()}\n", encoding="utf-8")

    # A host abort arrives as SIGINT or SIGTERM on the pty; exit quietly like QEMU.
    signal.signal(signal.SIGINT, lambda *_: sys.exit(0))
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))

    emit("login: ")
    read_line()
    emit("Password: ")
    read_line()
    emit("\nraven# ")
    while True:
        line = read_line()
        if not line:
            return 0
        if "/bin/brush" in line:
            break

    emit("soak-ready\n")
    for number in range(1, cycles + 1):
        emit(f"soak-cycle: {number}\n")
        emit("soak-ping: 0\n")
        emit(f"soak-write: {number}\n")
        emit("soak-fork: 0\n")
        emit("soak-sync: 0\n")
        emit("consd running\n")
        emit("vfsd running\n")
        emit("soak-services: 0\n")
        emit(f"soak-cycle-done: {number}\n")
        if mode == "stall" and number >= stall_after:
            time.sleep(silence)
            return 0
        time.sleep(interval)

    emit("soak-done\n")
    while True:
        line = read_line()
        if not line or "exit 0" in line:
            return 0


if __name__ == "__main__":
    sys.exit(main())
