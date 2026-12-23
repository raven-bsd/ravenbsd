#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Export the authoritative native syscall numbers for the C host."""
import pathlib
import re
import sys

source = pathlib.Path(sys.argv[1]).read_text()
rows = re.findall(r"^\s+([A-Z][A-Z_0-9]*) = (0x[0-9a-fA-F]+);$", source, re.M)
rows += re.findall(
    r"^pub const ([A-Z][A-Z_0-9]*): usize = (0x[0-9a-fA-F]+);$", source, re.M
)
if not rows or len({name for name, _ in rows}) != len(rows):
    raise SystemExit("invalid or duplicate Raven syscall declarations")
print("/* Generated from crates/raven-abi/src/syscall.rs; do not edit. */")
for name, value in rows:
    print(f"#define RAVEN_SYSCALL_{name} {value}")
types = pathlib.Path(sys.argv[1]).with_name("types.rs").read_text()
exact = re.search(r"pub const REQUIRE_EXACT: u32 = ([0-9]+);", types)
if not exact:
    raise SystemExit("missing namespace::REQUIRE_EXACT")
print(f"#define RAVEN_REQUIRE_EXACT {exact[1]}")
