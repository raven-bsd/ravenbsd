#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Page-window plus in-page-offset contract for the unaligned virtio-mmio transport.

S792 makes `create_mmio` map the page containing `0x0a003e00` and return the virtual base at
the original in-page offset; the existing devd grant and virtio-net map the handle unchanged.
This test fixes that contract in two rows:

* the pure arithmetic for `0x0a003e00` (aligned window, offset, mapping length, overflow);
* the serial contract of `virtio-mmio-unaligned`: the device-1 row must reach the driver and
  netd, and the EINVAL resource line must be absent.

Run the model rows:

    python3 tests/boot/virtio-mmio/unaligned_ut.py

Check a qtest serial log:

    python3 tests/boot/virtio-mmio/unaligned_ut.py --serial build/qtest/virtio-mmio-unaligned.log
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

PAGE = 0x1000
TRANSPORT = 0x0A00_3E00
LENGTH = 0x1000


def page_window(base: int, length: int) -> tuple[int, int, int]:
    """Return (page-aligned base, in-page offset, page-covering mapped length)."""
    if length <= 0:
        raise ValueError("length must be positive")
    aligned = base & ~(PAGE - 1)
    offset = base - aligned
    span = offset + length
    mapped = (span + PAGE - 1) & ~(PAGE - 1)
    if mapped <= 0:
        raise ValueError("length overflows")
    return aligned, offset, mapped


class WindowContractTest(unittest.TestCase):
    def test_unaligned_transport_uses_the_containing_page_and_offset(self) -> None:
        aligned, offset, mapped = page_window(TRANSPORT, LENGTH)
        self.assertEqual(aligned, 0x0A00_3000)
        self.assertEqual(offset, 0xE00)
        self.assertEqual(mapped, 0x2000)
        self.assertEqual(aligned + offset, TRANSPORT)

    def test_requested_length_stays_inside_the_mapped_window(self) -> None:
        _aligned, offset, mapped = page_window(TRANSPORT, LENGTH)
        self.assertLessEqual(offset + LENGTH, mapped)

    def test_returning_the_aligned_base_without_the_offset_is_rejected(self) -> None:
        aligned, offset, _mapped = page_window(TRANSPORT, LENGTH)
        virtual_base = aligned + offset
        self.assertNotEqual(aligned, virtual_base)
        self.assertEqual(virtual_base, TRANSPORT)

    def test_aligned_base_keeps_zero_offset(self) -> None:
        aligned, offset, mapped = page_window(0x0A00_0000, 0x200)
        self.assertEqual((aligned, offset, mapped), (0x0A00_0000, 0, PAGE))

    def test_offset_plus_length_can_cross_a_page(self) -> None:
        aligned, offset, mapped = page_window(0x0A00_3E00, 0x400)
        self.assertEqual((aligned, offset, mapped), (0x0A00_3000, 0xE00, 0x2000))

    def test_zero_length_is_rejected(self) -> None:
        with self.assertRaises(ValueError):
            page_window(TRANSPORT, 0)


class SerialContractTest(unittest.TestCase):
    serial: Path | None = None

    def test_qtest_serial_has_the_mapped_device_and_no_einval(self) -> None:
        if self.serial is None:
            self.skipTest("run with --serial <path>")
        text = self.serial.read_text(errors="replace")
        lines = [line for line in text.splitlines() if "login: " in line or "devd:" in line]
        joined = "\n".join(lines)
        for required in (
            r"devd: dtb virtio-mmio /virtio_mmio@a003e00 magic=0x74726976 version=2 device=1",
            r"devd: dtb driver virtio-net compatible=virtio,mmio device=/virtio_mmio@a003e00",
            r"devd: dtb launch virtio-net bar=0 size=0x200",
            r"virtio-net: transport=mmio id=1",
            r"netd: interface eth0 10\.0\.2\.15/24",
        ):
            self.assertRegex(joined, required)
        self.assertNotRegex(joined, r"resource Bar .*invalid argument")


if __name__ == "__main__":
    if "--serial" in sys.argv:
        position = sys.argv.index("--serial")
        if position + 1 >= len(sys.argv):
            raise SystemExit("--serial needs a path")
        SerialContractTest.serial = Path(sys.argv[position + 1])
        del sys.argv[position:position + 2]
    unittest.main()
