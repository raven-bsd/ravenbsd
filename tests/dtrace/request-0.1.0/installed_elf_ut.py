# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Negative controls for installed ELF auditing."""
import struct
import unittest

import installed_elf


class InstalledElfTest(unittest.TestCase):
    def static_elf(self):
        data = bytearray(64)
        data[:6] = b"\x7fELF\x02\x01"
        struct.pack_into("<HH", data, 16, 2, 62)
        struct.pack_into("<Q", data, 32, 64)
        struct.pack_into("<HH", data, 54, 56, 0)
        return data

    def test_only_first_init_is_a_static_application_exception(self):
        data = self.static_elf()
        self.assertEqual(installed_elf.elf("/init", data, "x86_64")["category"],
                         "required-static-first-init")
        for path in ["/bin/dtrace", "/sbin/vfsd", "/bin/getty"]:
            with self.assertRaisesRegex(ValueError, "static"):
                installed_elf.elf(path, data, "x86_64")

    def test_wrong_machine_and_truncated_headers_reject(self):
        data = self.static_elf()
        with self.assertRaisesRegex(ValueError, "machine"):
            installed_elf.elf("/init", data, "aarch64")
        struct.pack_into("<H", data, 56, 1)
        with self.assertRaisesRegex(ValueError, "headers"):
            installed_elf.elf("/init", data, "x86_64")

    def test_missing_nonexecutable_static_or_wrong_filesystem_cli_reject(self):
        good = {"filesystem": "ufs-root", "path": "/bin/dtrace",
                "category": "dynamic-application", "mode": 0o755}
        installed_elf.require_cli([good], "ufs-root")
        for records in [[], [dict(good, mode=0o644)],
                        [dict(good, category="required-static-first-init")],
                        [dict(good, filesystem="boot-initfs")], [good, good]]:
            with self.assertRaises(ValueError):
                installed_elf.require_cli(records, "ufs-root")

    def test_dynamic_cli_requires_pie_libc_and_no_textrel(self):
        data = bytearray(768)
        data[:6] = b"\x7fELF\x02\x01"
        struct.pack_into("<HH", data, 16, 3, 62)
        struct.pack_into("<Q", data, 32, 64)
        struct.pack_into("<HH", data, 54, 56, 3)
        interp = b"/usr/libexec/ld-elf.so.1\0"
        data[384:384 + len(interp)] = interp
        data[512:523] = b"\0libc.so.1\0"
        for index, header in enumerate([
            (1, 5, 0, 0, 0, len(data), len(data), 4096),
            (3, 4, 384, 384, 0, len(interp), len(interp), 1),
            (2, 6, 576, 576, 0, 64, 64, 8),
        ]):
            struct.pack_into("<IIQQQQQQ", data, 64 + 56 * index, *header)
        for index, entry in enumerate([(5, 512), (1, 1), (0, 0), (0, 0)]):
            struct.pack_into("<QQ", data, 576 + 16 * index, *entry)
        self.assertEqual(installed_elf.elf("/bin/dtrace", data, "x86_64")["category"],
                         "dynamic-application")
        for tag, value in [(22, 0), (30, 4)]:
            damaged = bytearray(data)
            struct.pack_into("<QQ", damaged, 608, tag, value)
            with self.assertRaisesRegex(ValueError, "TEXTREL"):
                installed_elf.elf("/bin/dtrace", damaged, "x86_64")
        data[513:522] = b"other.so1"
        with self.assertRaisesRegex(ValueError, "invalid dynamic"):
            installed_elf.elf("/bin/dtrace", data, "x86_64")
