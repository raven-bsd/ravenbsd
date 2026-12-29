#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Use the donor's device and audio ABI in the attachment translation unit."""
import json
from pathlib import Path
import subprocess
import sys

out = Path(sys.argv[1])
flags = json.loads((out / "netbsd/cc.json").read_text())
source = Path(__file__).parent / "src/vcaudio_attach.c"
sys.exit(subprocess.call(["clang", *flags, "-c", source, "-o", out / "obj/vcaudio_attach.o"]))
