#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Use the image verifier for both Pi SD maintenance commands."""
import sys
from pathlib import Path

from run import Partition, VerifyError, verify_fat


if __name__ == "__main__":
    image, start, sectors, manifest = sys.argv[1:]
    fat = Partition("BOOT", "", int(start), int(sectors))
    try:
        for row in verify_fat(Path(image), fat, Path(manifest)):
            print(f"FAT {row['path']} {row['bytes']} bytes ok")
    except VerifyError as error:
        sys.exit(str(error))
