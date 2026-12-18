#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

"""Check staged DTrace definitions against the Raven C ABI."""

import pathlib
import re
import sys
import unittest


class DLibraryTest(unittest.TestCase):
    def definitions(self, name):
        source = (self.library / name).read_text()
        self.assertIn("CDDL HEADER START", source)
        definitions = re.findall(r"^inline int ([A-Z][A-Z_0-9]*) = ([-A-Z_0-9]+);$",
                                 source, flags=re.MULTILINE)
        self.assertEqual(len(definitions), len(dict(definitions)))
        return source, dict(definitions)

    def constants(self, name):
        source = (self.sysroot / "usr" / "include" / "bits" / name).read_text()
        return {key: int(value) for key, value in
                re.findall(r"^#define ([A-Z][A-Z_0-9]*) ([0-9]+)$", source, flags=re.MULTILINE)}

    def test_errno_library_exposes_native_errors(self):
        source, definitions = self.definitions("errno.d")
        expected = self.constants("errno.h")
        expected["ELAST"] = max(expected.values())
        actual = {
            key: int(definitions.get(value, value))
            for key, value in definitions.items()
        }
        self.assertEqual(actual, expected)
        self.assertIn('errno == EINTR ?', source)
        for name in ("ERESTART", "EJUSTRETURN", "ENOIOCTL", "EDIRIOCTL", "ERELOOKUP"):
            self.assertNotIn(name, source)

    def test_signal_library_preserves_signal_and_child_status_numbers(self):
        source, definitions = self.definitions("signal.d")
        expected = self.constants("signum.h")
        self.assertEqual({name: int(value) for name, value in definitions.items()},
                         {name: expected[name] for name in definitions})
        self.assertEqual(len(definitions), 39)
        self.assertIn('signal == SIGCHLD ?', source)
        self.assertIn('child_signal == CLD_STOPPED ?', source)


if __name__ == "__main__":
    DLibraryTest.sysroot = pathlib.Path(sys.argv.pop(1))
    DLibraryTest.library = pathlib.Path(sys.argv.pop(1))
    unittest.main()
