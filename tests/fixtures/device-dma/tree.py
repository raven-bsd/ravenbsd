#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Extend the existing QEMU flat-boot DTB with non-dereferenced device resources."""
import pathlib
import struct
import sys


def cells(*values):
    return b"".join(struct.pack(">I", v) for v in values)


source = pathlib.Path("tests/fixtures/dma-isolation/dma-window.dtb.hex")
data = bytes.fromhex(source.read_text())
_, _, pos, strings = struct.unpack_from(">4I", data)
stack = []
root = None
while True:
    token = struct.unpack_from(">I", data, pos)[0]
    pos += 4
    if token == 1:
        end = data.index(0, pos)
        node = [data[pos:end], {}, []]
        pos = (end + 4) & ~3
        if stack:
            stack[-1][2].append(node)
        else:
            root = node
        stack.append(node)
    elif token == 2:
        stack.pop()
    elif token == 3:
        n, k = struct.unpack_from(">II", data, pos)
        pos += 8
        end = data.index(0, strings + k)
        stack[-1][1][data[strings+k:end]] = data[pos:pos+n]
        pos = (pos+n+3) & ~3
    elif token == 9:
        break
    else:
        assert token == 4

soc = next(n for n in root[2] if n[0] == b"soc")
soc[1][b"dma-ranges"] = cells(0xc0000000, 0, 0x40000000, 0x20000000)
# Root cells are 2/2; each artificial bus uses 2/2 and direct physical reg values.
for name, reg, dma in [
    (b"scb", 0xfd580000, cells(4, 0x7c000000, 0, 0xfc000000, 0, 0x03800000,
                             0, 0x40000000, 0, 0x40000000, 0, 0x20000000)),
    (b"emmc2bus", 0xfe340000, cells(0, 0xc0000000, 0, 0x40000000, 0, 0x20000000)),
    (b"identitybus", 0xfe400000, b""),
]:
    root[2].append([name, {b"#address-cells": cells(2), b"#size-cells": cells(2),
                          b"ranges": b"", b"dma-ranges": dma},
                    [[b"device", {b"reg": cells(0, reg, 0, 0x10000)}, []]]])
root[2].append([b"pcie@fd500000", {
    b"compatible": b"brcm,bcm2711-pcie\0", b"device_type": b"pci\0",
    b"#address-cells": cells(3), b"#size-cells": cells(2),
    b"reg": cells(0, 0xfd500000, 0, 0x10000),
    b"ranges": cells(0x02000000, 0, 0xf8000000, 6, 0, 0, 0x04000000),
    b"dma-ranges": cells(0x02000000, 1, 0, 0, 0x40000000, 0, 0x20000000)}, []])

structure = bytearray()
names = bytearray()


def emit(node):
    name, props, children = node
    structure.extend(cells(1) + name + b"\0")
    structure.extend(b"\0" * (-len(structure) % 4))
    for key, value in props.items():
        offset = len(names)
        names.extend(key + b"\0")
        structure.extend(cells(3, len(value), offset) + value)
        structure.extend(b"\0" * (-len(structure) % 4))
    for child in children:
        emit(child)
    structure.extend(cells(2))


emit(root)
structure.extend(cells(9))
off_strings = 56 + len(structure)
header = cells(0xd00dfeed, off_strings + len(names), 56, off_strings, 40,
               17, 16, 0, len(names), len(structure))
pathlib.Path(sys.argv[1]).write_bytes(header + bytes(16) + structure + names)
