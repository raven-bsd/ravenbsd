#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Verify the hosted driver closure before linking the Raven host."""
import json
import re
import subprocess
import sys
from pathlib import Path

out = Path(sys.argv[1])
obj = out / "vcaudio-netbsd.o"
symbols = subprocess.check_output(["llvm-nm", obj], text=True)
for entry in ("vcaudio_ca", "vchiq_intr", "vchiq_init", "vchiq_core_initialize",
              "vchiq_platform_attach", "vchiq_set_softc", "vchi_service_open"):
    assert re.search(rf"^[0-9a-f]+ [DT] {entry}$", symbols, re.M), entry
asm = subprocess.check_output(["llvm-objdump", "-d", obj], text=True)
assert not re.search(r"\b(?:mrs|msr)\b.*_EL[123]\b", asm, re.I)
assert " U rump_lwproc_curlwp_hypercall" in symbols
inputs = json.loads((out / "vcaudio-inputs.json").read_text())
assert len([p for p in inputs["sha256"] if p.endswith(".c")]) == 10
assert len(inputs["advertising"]) == 10
notices = (out / "SOURCE-LICENSES.txt").read_bytes()
for path in inputs["sha256"]:
    assert path.encode() in notices, path
for credit in ("Brini", "Causality Limited", "RiscBSD", "Lawrence Berkeley",
               "Christopher G. Demetriou", "NetBSD Project"):
    assert credit in (out / "NOTICE").read_text(), credit
print("vcaudio: upstream sources, AArch64 rump entry points and notices verified")
