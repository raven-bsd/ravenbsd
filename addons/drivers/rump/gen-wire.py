#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Export the authoritative scheme packet layout for the C driver host."""
import pathlib
import re
import sys

source = pathlib.Path(sys.argv[1]).read_text()
types = {"u8": "uint8_t", "u16": "uint16_t", "u32": "uint32_t",
         "i32": "int32_t", "u64": "uint64_t", "Attachment": "struct Attachment"}
print("#ifndef RAVEN_HOST_WIRE_H\n#define RAVEN_HOST_WIRE_H")
print("#include <stdint.h>\n#include <stddef.h>")
for name in ("MAX_PATH", "MAX_DATA", "MAX_GROUPS", "MAX_ATTACHMENTS"):
    match = re.search(rf"pub const {name}: usize = (\d+);", source)
    if not match:
        raise SystemExit(f"cannot export {name}")
    print(f"#define {name} {match[1]}")
for name in ("Attachment", "SchemePacket"):
    body = re.search(rf"pub struct {name} \{{(.*?)^\}}", source, re.S | re.M)[1]
    fields = re.findall(r"^\s+pub (\w+): ([^,\n]+),", body, re.M)
    if not fields:
        raise SystemExit(f"cannot export {name}")
    print(f"struct {name} {{")
    for field, ty in fields:
        array = re.fullmatch(r"\[(\w+); (\w+)\]", ty)
        if array:
            print(f"    {types[array[1]]} {field}[{array[2]}];")
        else:
            print(f"    {types[ty]} {field};")
    print("};")
for field, value in re.findall(r"offset_of!\(SchemePacket, (\w+)\) == (\d+)", source):
    print(f'_Static_assert(offsetof(struct SchemePacket, {field}) == {value}, "{field} ABI");')
size = re.search(r"PACKET_SIZE == (\d+)", source)[1]
print(f'_Static_assert(sizeof(struct SchemePacket) == {size}, "packet ABI");')
print("#endif")
