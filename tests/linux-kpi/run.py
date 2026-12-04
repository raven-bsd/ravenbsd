#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Run the P4-KPI QEMU proof.

The case boots the devd-test profile with QEMU's e1000 device at PCI 00:04.0.
The fixture builds the Linux KPI host and stages the driver process in the
initfs; the qtest asserts the probe and one TX/RX frame on the serial console.
"""

import argparse
import os
import subprocess
import sys

CASE = "linux-kpi"
TIMEOUT_SECONDS = 900


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--accel", default="tcg", choices=["tcg", "kvm"])
    args = parser.parse_args()

    if args.accel != "tcg":
        print("linux-kpi: the case is pinned to TCG", file=sys.stderr)
        return 2

    root = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    env = dict(os.environ)
    env["RAVEN_QT_ARCH"] = "x86_64"
    command = ["cargo", "xtask", "qtest", "--case", CASE, "--arch", "x86_64"]
    try:
        completed = subprocess.run(
            command,
            cwd=root,
            env=env,
            timeout=TIMEOUT_SECONDS,
            check=False,
        )
    except subprocess.TimeoutExpired:
        print(f"linux-kpi: TIMEOUT after {TIMEOUT_SECONDS}s", file=sys.stderr)
        return 124
    return completed.returncode


if __name__ == "__main__":
    raise SystemExit(main())
