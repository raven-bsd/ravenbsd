#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Verify that the UFS loader case shared the hot DSO text page."""

import argparse
from pathlib import Path
import re


MIB = 1024 * 1024
LAUNCH = re.compile(
    r"^vf01: (first|overlap|reopen) pid=\d+ text=(0x[0-9a-f]+)"
    r" read_bytes=(\d+) minor=\d+ major=\d+ rss=\d+ ns=\d+$",
    re.MULTILINE,
)
LEAF = re.compile(r"\bfile-rx:?\s+va=(0x[0-9a-f]+) s=(\d+) o=(\d+) p=(\d+) f=(\d+)")


def verify(text):
    launches = LAUNCH.findall(text)
    if [row[0] for row in launches] != ["first", "overlap", "reopen"]:
        raise ValueError(f"expected three completed launches, got {launches}")

    addresses = {}
    for address, space, backing, page, frame in LEAF.findall(text):
        addresses.setdefault(int(address, 16), set()).add((space, backing, page, frame))
    samples = []
    for label, address, count in launches:
        if int(count) >= MIB // 2:
            raise ValueError(f"{label} copied bulk text: {count} read bytes")
        page_address = int(address, 16) & ~4095
        matching = addresses.get(page_address, set())
        if len(matching) != 1:
            raise ValueError(f"{label} lacks an unambiguous managed RX sample: {matching}")
        samples.append(matching.pop())

    first, overlap, reopen = samples
    if len({first[0], overlap[0], reopen[0]}) != 3:
        raise ValueError(f"expected three address spaces, got {samples}")
    if first[1:] != overlap[1:] or first[1:] != reopen[1:]:
        raise ValueError(f"DSO backing/page/frame changed: {samples}")
    if "vf01: UFS overlap, reopen and writer readmission ok" not in text:
        raise ValueError("the UFS lifetime checks did not finish")
    return first[1:]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("serial", type=Path)
    args = parser.parse_args()
    backing, page, frame = verify(args.serial.read_text(errors="replace"))
    print(f"{args.serial.name}: shared backing {backing}, file page {page}, frame slot {frame}")
