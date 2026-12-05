#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""virtio-MMIO identity and node-order tests for the S85i-VIRTIO discovery.

The register model follows the virtio 1.2 MMIO transport: MagicValue `0x74726976`,
Version 2, DeviceID 0 for an empty slot and 1 for virtio-net, plus DeviceFeatures and
Status. The selection contract is the driver manifest's requested DeviceID, never the
first compatible node.

Run the self-contained model tests:

    python3 tests/boot/virtio-mmio/dtb_ut.py

Check a generated QEMU `virt` tree for the empty-before-net ordering:

    python3 tests/boot/virtio-mmio/dtb_ut.py --dtb build/fixtures/virt-dtb/virt.dtb
"""

from __future__ import annotations

import struct
import sys
import unittest
from pathlib import Path

MAGIC = 0x7472_6976
VERSION = 2
MAGIC_VALUE = 0x000
VERSION_REG = 0x004
DEVICE_ID = 0x008
DEVICE_FEATURES = 0x010
STATUS = 0x070
PAGE = 0x1000
FDT_MAGIC = 0xD00D_FEED
FDT_BEGIN_NODE = 1
FDT_END_NODE = 2
FDT_PROP = 3
FDT_END = 9


class Slot:
    """One virtio-mmio slot as seen through its identity page."""

    def __init__(self, base: int, device_id: int) -> None:
        self.base = base
        self.device_id = device_id

    def registers(self) -> dict[int, int]:
        return {
            MAGIC_VALUE: MAGIC,
            VERSION_REG: VERSION,
            DEVICE_ID: self.device_id,
            DEVICE_FEATURES: 0x0100_0000,
            STATUS: 0,
        }

    def identity(self) -> dict[str, int]:
        registers = self.registers()
        return {
            "magic": registers[MAGIC_VALUE],
            "version": registers[VERSION_REG],
            "device_id": registers[DEVICE_ID],
            "features": registers[DEVICE_FEATURES],
            "status": registers[STATUS] & 0xFF,
        }


def matches(identity: dict[str, int], requested: int) -> bool:
    return (
        requested != 0
        and identity["magic"] == MAGIC
        and identity["version"] == VERSION
        and identity["device_id"] == requested
    )


def select(slots: list[Slot], requested: int) -> Slot | None:
    for slot in slots:
        if matches(slot.identity(), requested):
            return slot
    return None


def first_slot(slots: list[Slot]) -> Slot | None:
    return slots[0] if slots else None


def dump_strings(blob: bytes) -> tuple[int, int, int]:
    if len(blob) < 40:
        raise ValueError("truncated FDT header")
    magic, _total, off_struct, off_strings, _off_rsv, _ver, _last, _boot, _sz_str, _sz_struct = (
        struct.unpack(">10I", blob[:40])
    )
    if magic != FDT_MAGIC:
        raise ValueError(f"bad FDT magic {magic:#x}")
    return off_struct, off_strings, _sz_struct


def virtio_nodes(blob: bytes) -> list[tuple[str, int]]:
    """Return (path, reg base) for every virtio,mmio node in tree order."""
    off_struct, off_strings, size_struct = dump_strings(blob)
    nodes: list[tuple[str, int]] = []
    path: list[str] = []
    current: dict[str, bytes] = {}
    position = off_struct
    end = off_struct + size_struct
    while position < end:
        token = struct.unpack(">I", blob[position:position + 4])[0]
        position += 4
        if token == FDT_BEGIN_NODE:
            stop = blob.index(b"\0", position)
            path.append(blob[position:stop].decode())
            position = (stop + 4) & ~3
            current = {}
        elif token == FDT_END_NODE:
            compatible = current.get("compatible", b"").split(b"\0")
            if b"virtio,mmio" in compatible and "reg" in current:
                cells = struct.unpack(
                    f">{len(current['reg']) // 4}I", current["reg"]
                )
                if len(cells) >= 4:
                    nodes.append(("/" + "/".join(path), cells[1]))
            path.pop()
        elif token == FDT_PROP:
            length, name_offset = struct.unpack(">II", blob[position:position + 8])
            position += 8
            name_end = blob.index(b"\0", off_strings + name_offset)
            name = blob[off_strings + name_offset:name_end].decode()
            current[name] = blob[position:position + length]
            position = (position + length + 3) & ~3
        elif token == FDT_END:
            break
    return nodes


class IdentityModelTest(unittest.TestCase):
    def test_magic_version_and_device_id_are_exact(self) -> None:
        identity = Slot(0x0A00_0000, 1).identity()
        self.assertEqual(identity["magic"], 0x7472_6976)
        self.assertEqual(identity["version"], 2)
        self.assertEqual(identity["device_id"], 1)

    def test_empty_slot_is_not_a_net_match(self) -> None:
        self.assertFalse(matches(Slot(0x0A00_0000, 0).identity(), 1))

    def test_device_zero_before_device_one_selects_the_net(self) -> None:
        slots = [Slot(0x0A00_0000, 0), Slot(0x0A00_1000, 1)]
        selected = select(slots, 1)
        self.assertIsNotNone(selected)
        self.assertEqual(selected.base, 0x0A00_1000)
        self.assertEqual(first_slot(slots).base, 0x0A00_0000)

    def test_first_slot_selection_is_the_regression(self) -> None:
        slots = [Slot(0x0A00_0000, 0), Slot(0x0A00_1000, 1)]
        self.assertNotEqual(first_slot(slots).identity()["device_id"], 1)

    def test_foreign_device_is_skipped(self) -> None:
        slots = [Slot(0x0A00_0000, 2), Slot(0x0A00_1000, 1)]
        self.assertEqual(select(slots, 1).base, 0x0A00_1000)

    def test_legacy_transport_is_not_selected(self) -> None:
        slot = Slot(0x0A00_0000, 1)
        identity = slot.identity()
        identity["version"] = 1
        self.assertFalse(matches(identity, 1))


class DtbOrderTest(unittest.TestCase):
    dtb: str | None = None

    def test_generated_qemu_tree_has_empty_slots_before_the_net(self) -> None:
        if self.dtb is None:
            self.skipTest("run with --dtb <path>")
        blob = Path(self.dtb).read_bytes()
        nodes = virtio_nodes(blob)
        self.assertGreaterEqual(len(nodes), 9, f"only {len(nodes)} virtio nodes")
        addresses = [base for _path, base in nodes]
        self.assertEqual(addresses[:9], [0x0A00_0000 + index * 0x200 for index in range(9)])
        self.assertEqual(nodes[0][1], 0x0A00_0000)
        self.assertEqual(nodes[8][1], 0x0A00_1000)


if __name__ == "__main__":
    if "--dtb" in sys.argv:
        position = sys.argv.index("--dtb")
        if position + 1 >= len(sys.argv):
            raise SystemExit("--dtb needs a path")
        DtbOrderTest.dtb = sys.argv[position + 1]
        del sys.argv[position:position + 2]
    unittest.main()
