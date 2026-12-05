#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Generate the aarch64 QEMU `virt` virtio-mmio transport tree.

QEMU's `virt` machine exposes 32 transports at `0x0a000000 + 0x200 * n`, SPI
16 + n, and assigns the first free device to the highest bus first. The qtest
puts virtio-net on `virtio-mmio-bus.8`, so nodes 0..7 are empty device-0
transports before the device-1 transport at 0x0a001000. The tree is a
construction of this fixture from the QEMU machine layout; it is not a copy of
the QEMU DTB.

    python3 tests/boot/virtio-mmio/generate_dtb.py --out build/fixtures/virt-dtb/virt.dtb
"""

from __future__ import annotations

import argparse
import struct
from pathlib import Path

FDT_MAGIC = 0xD00D_FEED
FDT_BEGIN_NODE = 1
FDT_END_NODE = 2
FDT_PROP = 3
FDT_END = 9
HEADER_BYTES = 40
RSVMAP_BYTES = 16
GIC_PHANDLE = 1
VIRTIO_COUNT = 32
VIRTIO_BASE = 0x0A00_0000
VIRTIO_STRIDE = 0x200
VIRTIO_SPI_BASE = 16


def be32(values: list[int]) -> bytes:
    return b"".join(struct.pack(">I", value & 0xFFFF_FFFF) for value in values)


def text(value: str) -> bytes:
    return value.encode() + b"\0"


def text_list(values: list[str]) -> bytes:
    return b"".join(text(value) for value in values)


def pad4(block: bytearray) -> None:
    while len(block) % 4:
        block.append(0)


class Node:
    def __init__(self, name: str, props: list[tuple[str, bytes]],
                 children: list["Node"] | None = None) -> None:
        self.name = name
        self.props = props
        self.children = children or []


def encode_node(node: Node, strings: dict[str, int], string_blob: bytearray,
                structure: bytearray) -> None:
    structure += struct.pack(">I", FDT_BEGIN_NODE)
    structure += node.name.encode() + b"\0"
    pad4(structure)
    for name, value in node.props:
        if name not in strings:
            strings[name] = len(string_blob)
            string_blob += name.encode() + b"\0"
        structure += struct.pack(">III", FDT_PROP, len(value), strings[name])
        structure += value
        pad4(structure)
    for child in node.children:
        encode_node(child, strings, string_blob, structure)
    structure += struct.pack(">I", FDT_END_NODE)


def encode_tree(root: Node) -> bytes:
    strings: dict[str, int] = {}
    string_blob = bytearray()
    structure = bytearray()
    encode_node(root, strings, string_blob, structure)
    structure += struct.pack(">I", FDT_END)
    struct_offset = HEADER_BYTES + RSVMAP_BYTES
    strings_offset = struct_offset + len(structure)
    total = strings_offset + len(string_blob)
    header = struct.pack(
        ">10I",
        FDT_MAGIC,
        total,
        struct_offset,
        strings_offset,
        HEADER_BYTES,
        17,
        16,
        0,
        len(string_blob),
        len(structure),
    )
    return header + bytes(RSVMAP_BYTES) + bytes(structure) + bytes(string_blob)


def gic_node() -> Node:
    return Node(
        "intc@8000000",
        [
            ("compatible", text_list(["arm,cortex-a15-gic", "arm,gic-400"])),
            ("reg", be32([0, 0x0800_0000, 0, 0x1_0000, 0, 0x0801_0000, 0, 0x1_0000])),
            ("interrupt-controller", b""),
            ("#interrupt-cells", be32([3])),
            ("phandle", be32([GIC_PHANDLE])),
        ],
    )


def virtio_node(index: int) -> Node:
    base = VIRTIO_BASE + index * VIRTIO_STRIDE
    return Node(
        f"virtio_mmio@{base:x}",
        [
            ("compatible", text_list(["virtio,mmio"])),
            ("reg", be32([0, base, 0, VIRTIO_STRIDE])),
            ("interrupt-parent", be32([GIC_PHANDLE])),
            ("interrupts", be32([0, VIRTIO_SPI_BASE + index, 1])),
            ("status", text("okay")),
        ],
    )


def build() -> bytes:
    root = Node(
        "",
        [
            ("#address-cells", be32([2])),
            ("#size-cells", be32([2])),
            ("compatible", text_list(["raven,qemu-virt"])),
            ("model", text("RavenBSD QEMU virt")),
            ("interrupt-parent", be32([GIC_PHANDLE])),
        ],
        [gic_node()] + [virtio_node(index) for index in range(VIRTIO_COUNT)],
    )
    return encode_tree(root)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", required=True)
    arguments = parser.parse_args()
    output = Path(arguments.out)
    output.parent.mkdir(parents=True, exist_ok=True)
    blob = build()
    output.write_bytes(blob)
    print(f"virtio-mmio: wrote {output} ({len(blob)} bytes, {VIRTIO_COUNT} transports)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
