#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

"""Check the upstream Git blobs without needing a donor checkout or network."""

import hashlib
import pathlib
import unittest


ROOT = pathlib.Path(__file__).resolve().parents[2] / "addons" / "dtrace" / "freebsd"
KERNEL = "sys/cddl/contrib/opensolaris/uts/common"
ENGINE = KERNEL + "/dtrace"

KERNEL_BLOBS = {
    f"{ENGINE}/dtrace.c": ("11d499953c853bb0daf0d83d9b5eba88ce1a2c23", "CDDL-1.0"),
    f"{ENGINE}/dtrace_xoroshiro128_plus.c": ("fbc656a90e5c98999447212afceea4f7a97cab02", "BSD-2-Clause"),
    f"{ENGINE}/dtrace_xoroshiro128_plus.h": ("73b17226428fcb2952141bbf03f87523a5088c88", "BSD-2-Clause"),
    f"{KERNEL}/sys/dtrace.h": ("c322071c6193f385e9704a47d266eebd5cd05c25", "CDDL-1.0"),
    f"{KERNEL}/sys/dtrace_impl.h": ("88d3d88ddfcb7a220baf2c7825928d7dbcd57638", "CDDL-1.0"),
    "cddl/contrib/opensolaris/OPENSOLARIS.LICENSE": ("da23621dc843ef762a04d3e9937be4ef485adc9d", None),
}


class FreeBsdImportTest(unittest.TestCase):
    def test_kernel_engine_and_license_match_the_pinned_freebsd_blobs(self):
        for path, (expected, license_id) in KERNEL_BLOBS.items():
            with self.subTest(path=path):
                source = (ROOT / path).read_bytes()
                if license_id is not None:
                    # Strip only the SPDX annotation added for Raven's provenance checker.
                    header = f"/* SPDX-License-Identifier: {license_id} */\n".encode()
                    self.assertTrue(source.startswith(header))
                    source = source[len(header):]
                blob = f"blob {len(source)}\0".encode() + source
                self.assertEqual(hashlib.sha1(blob).hexdigest(), expected)


if __name__ == "__main__":
    unittest.main()
