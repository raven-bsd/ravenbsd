#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""SD deployment geometry and read-back regressions; regular files only."""

import io
import pathlib
import runpy
import struct
import unittest
import zlib

ROOT = pathlib.Path(__file__).resolve().parents[2]
DEPLOY = runpy.run_path(str(ROOT / "scripts/pi4-deploy.py"))


def header(current, backup, entries):
    data = bytearray(512)
    struct.pack_into("<8sIIIIQQQQ16sQIII", data, 0, b"EFI PART",
                     0x10000, 92, 0, 0, current, backup, 34, 94,
                     b"D" * 16, entries, 128, 128, 0)
    return data


def checksum(data):
    struct.pack_into("<I", data, 16, 0)
    struct.pack_into("<I", data, 16, zlib.crc32(data[:92]))


def image_bytes():
    data = bytearray(128 * 512)
    data[510:512] = b"\x55\xaa"
    data[450] = 0xee
    struct.pack_into("<II", data, 454, 1, 127)
    entries = bytearray(32 * 512)
    entries[:16] = b"T" * 16
    entries[16:32] = b"P" * 16
    struct.pack_into("<QQ", entries, 32, 34, 60)
    for current, backup, table in [(1, 127, 2), (127, 1, 95)]:
        hdr = header(current, backup, table)
        struct.pack_into("<I", hdr, 88, zlib.crc32(entries))
        checksum(hdr)
        data[current * 512:(current + 1) * 512] = hdr
        data[table * 512:(table + 32) * 512] = entries
    data[34 * 512:61 * 512] = b"p" * (27 * 512)
    return bytes(data)


class DeployTests(unittest.TestCase):
    def test_verifier_detects_payload_and_backup_corruption(self):
        source = image_bytes()
        for offset in [34 * 512, 256 * 512]:
            target = io.BytesIO(b"\xa5" * (257 * 512))
            DEPLOY["deploy"](io.BytesIO(source), target)
            target.seek(offset)
            byte = target.read(1)[0]
            target.seek(offset)
            target.write(bytes([byte ^ 1]))
            with self.assertRaisesRegex(ValueError, "read-back mismatch"):
                DEPLOY["deploy"](io.BytesIO(source), target, verify_only=True)

    def test_backup_moves_to_physical_end_and_payload_is_unchanged(self):
        source = image_bytes()
        for sectors in [128, 129, 257, 4096]:
            with self.subTest(sectors=sectors):
                target = io.BytesIO(b"\xa5" * (sectors * 512))
                DEPLOY["deploy"](io.BytesIO(source), target)
                data = target.getvalue()
                self.assertEqual(len(data), sectors * 512)
                self.assertEqual(struct.unpack_from("<Q", data, 512 + 32)[0], sectors - 1)
                self.assertEqual(data[(sectors - 1) * 512:][:8], b"EFI PART")
                for lba in [1, sectors - 1]:
                    hdr = bytearray(data[lba * 512:(lba + 1) * 512])
                    stored = struct.unpack_from("<I", hdr, 16)[0]
                    struct.pack_into("<I", hdr, 16, 0)
                    self.assertEqual(stored, zlib.crc32(hdr[:92]))
                    self.assertEqual(struct.unpack_from("<Q", hdr, 48)[0], sectors - 34)
                self.assertEqual(data[34 * 512:61 * 512], source[34 * 512:61 * 512])
                self.assertEqual(data[1024:34 * 512], source[1024:34 * 512])
                self.assertEqual(data[(sectors - 33) * 512:(sectors - 1) * 512],
                                 source[1024:34 * 512])
                self.assertEqual(struct.unpack_from("<I", data, 458)[0], sectors - 1)

    def test_invalid_source_or_short_target_does_not_write(self):
        bad_crc = bytearray(image_bytes())
        bad_crc[512 + 16] ^= 1
        bad_backup = bytearray(image_bytes())
        bad_backup[127 * 512 + 16] ^= 1
        bad_array = bytearray(image_bytes())
        bad_array[1024] ^= 1
        for source, length in [(bad_crc, 257 * 512), (bad_backup, 257 * 512),
                               (bad_array, 257 * 512), (image_bytes(), 127 * 512),
                               (image_bytes(), 257 * 512 + 1)]:
            target = io.BytesIO(b"\xa5" * length)
            before = target.getvalue()
            with self.assertRaises(ValueError):
                DEPLOY["deploy"](io.BytesIO(source), target)
            self.assertEqual(target.getvalue(), before)


if __name__ == "__main__":
    unittest.main()
