#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

"""Check the upstream Git blobs without needing a donor checkout or network."""

import hashlib
import pathlib
import stat
import unittest


ROOT = pathlib.Path(__file__).resolve().parents[2] / "addons" / "dtrace" / "freebsd"
KERNEL = "sys/cddl/contrib/opensolaris/uts/common"
ENGINE = KERNEL + "/dtrace"
FREEBSD_KERNEL = "sys/cddl/dev/dtrace"
USERLAND = "cddl/contrib/opensolaris"

KERNEL_BLOBS = {
    f"{ENGINE}/dtrace.c": ("11d499953c853bb0daf0d83d9b5eba88ce1a2c23", "CDDL-1.0"),
    f"{ENGINE}/dtrace_xoroshiro128_plus.c": ("fbc656a90e5c98999447212afceea4f7a97cab02", "BSD-2-Clause"),
    f"{ENGINE}/dtrace_xoroshiro128_plus.h": ("73b17226428fcb2952141bbf03f87523a5088c88", "BSD-2-Clause"),
    f"{KERNEL}/sys/dtrace.h": ("c322071c6193f385e9704a47d266eebd5cd05c25", "CDDL-1.0"),
    f"{KERNEL}/sys/dtrace_impl.h": ("88d3d88ddfcb7a220baf2c7825928d7dbcd57638", "CDDL-1.0"),
    f"{USERLAND}/OPENSOLARIS.LICENSE": ("da23621dc843ef762a04d3e9937be4ef485adc9d", None),
}

KERNEL_GLUE_BLOBS = {
    "stand/libsa/printf.c": ("053b54d31effca73e824da43ed3748454ebe80ad", "BSD-3-Clause"),
    "sys/sys/ctype.h": ("2e5827cc02f99463cb181965fc3ddd4bb518655f", None),
    "sys/cddl/contrib/opensolaris/common/util/strtolctype.h": ("91609cede4e1a5874b53978744f0dfcaa2205540", "CDDL-1.0"),
    "sys/cddl/compat/opensolaris/sys/cpuvar_defs.h": ("1bcc721b7c15cc81af4868c010d7e77278e817cd", "CDDL-1.0"),
    f"{FREEBSD_KERNEL}/dtrace_anon.c": ("8c525f528ed9531f86872525e951830d92571531", "CDDL-1.0"),
    f"{FREEBSD_KERNEL}/dtrace_cddl.h": ("c151c8cf96606625495eea93a8cb01a22fbf448e", "CDDL-1.0"),
    f"{FREEBSD_KERNEL}/dtrace_debug.inc": ("48b83789416530a426a3a1c51a0fef28c762efb0", None),
    f"{FREEBSD_KERNEL}/dtrace_ioctl.c": ("01d51197fde89eb2f4c84888c8f46da0f7ab4b26", "CDDL-1.0"),
    f"{FREEBSD_KERNEL}/dtrace_load.c": ("115e6d0a8ed7ba376b3e577c033a3350c625ae5d", "CDDL-1.0"),
    f"{FREEBSD_KERNEL}/dtrace_modevent.c": ("aeb237be31a0ab42e437eee0001403ff6d0564d7", "CDDL-1.0"),
    f"{FREEBSD_KERNEL}/dtrace_sysctl.c": ("d617fbd93973227d852417da1232de1407fa7636", "CDDL-1.0"),
    f"{FREEBSD_KERNEL}/dtrace_unload.c": ("48261787f3744896f54e4e4dbf8ee4dd0319e92c", "CDDL-1.0"),
    f"{FREEBSD_KERNEL}/dtrace_vtime.c": ("c766ba910691bf09a70fefd0e0f7a9c21341e476", "CDDL-1.0"),
    f"{KERNEL}/sys/ctf_api.h": ("6b7ab01b69296b0179ab5a91801c29b1344b9fe3", "CDDL-1.0"),
    "sys/sys/dtrace_bsd.h": ("4d5f9d827728166fc56ca08de00cb5a59fad27f9", None),
}

KERNEL_ISA_TREES = {
    f"{FREEBSD_KERNEL}/aarch64": "35ae6e8aff81115b3f0d345cab6728a3e1bc0140",
    f"{FREEBSD_KERNEL}/amd64": "64c333f860ba8753f03af5ba4660e74e40572b43",
    f"{FREEBSD_KERNEL}/x86": "1bca1c3c9dd6032f6de7c3cfddbfb61ab161f114",
}

LIBRARY_TREES = {
    f"{USERLAND}/lib/libdtrace/aarch64": "7d07d84fd807c42c3e2a635bd4eaeeb06ed6902e",
    f"{USERLAND}/lib/libdtrace/common": "e4ffa22c9ade5b1d1dd52b240c4f9d680d249890",
    f"{USERLAND}/lib/libdtrace/i386": "0486878010fd5b6a38185f902b396da2027e1ff2",
}

CTF_TREES = {
    f"{USERLAND}/common/ctf": "c5a6b64e33d172272e8584ac2c9fff1b9b199b88",
    f"{USERLAND}/lib/libctf/common": "bb1878e0490a6f4f4a1be398fa7699a02e24eb93",
}

ELF_TREES = {
    "contrib/elftoolchain/libelf": "f1c73e389a22407d3f3b90290f1433190b1349c1",
}

ELF_HEADERS = {
    "contrib/elftoolchain/common/_elftc.h": ("f964bf2ed8b851f13c9178185d8d48e09b9b8ed1", "BSD-2-Clause AND BSD-3-Clause"),
    "include/ar.h": ("70bf8ca206b61a60c152a4e178f5f73e42c3c317", None),
    "sys/sys/elf32.h": ("cc80e2f570619cf8767ed3d62cba5d349224a7af", None),
    "sys/sys/elf64.h": ("c3951032d3ee80cb2daea656504916342f1acb50", None),
    "sys/sys/elf_common.h": ("32621041cb449321418cf2b176e3a313728b03db", None),
}

CLI_BLOBS = {
    f"{USERLAND}/cmd/dtrace/dtrace.1": "ad639f337a72f3788dc32fc86ab5a64bc10a6c31",
    f"{USERLAND}/cmd/dtrace/dtrace.c": "162224478ec000582b07117b4df35a2ffce12c64",
}

D_LIBRARY_BLOBS = {
    "cddl/lib/libdtrace/errno.d": "2045e3a7433d63bb65ad94e92699eb64e29c9db4",
    "cddl/lib/libdtrace/signal.d": "0f9b2567cc0d409e0f8550aea7eb72dc77b3ca99",
}

COMPILER_HEADERS = {
    "cddl/compat/opensolaris/include/libproc.h": ("9c153cd817e9297b46e9d50a5727e2cd454d8a27", "BSD-2-Clause"),
    "cddl/lib/libdtrace/libproc_compat.h": ("1df758bc6b87615538b79984e90f0dd4ae180f5c", "BSD-2-Clause"),
    "lib/libproc/libproc.h": ("a77bdbb35b59f572f0f699bdf2c5964b26f32ced", None),
    "lib/librtld_db/rtld_db.h": ("41aa7409fbf36b114261268f3f4d0dd3faa385ea", None),
    "sys/cddl/dev/kinst/kinst.h": ("f0811a4a88d8fec71549296ad674096b5c7be577", "CDDL-1.0"),
    "sys/sys/linker.h": ("f8a5dda065124d3b9a4dced28ec16b30dfd57114", None),
    "sys/sys/module.h": ("b03b37f9308e7b1d192ff5a555052fe28a031a10", None),
    f"{USERLAND}/lib/libgen/common/gmatch.c": ("ae65019d3e9f1902cd91d2d07ef452441f77b23a", "CDDL-1.0"),
    f"{KERNEL}/sys/isa_defs.h": ("2e4281d959a816a77e07a5ac8e9d3f1b3571ee63", "CDDL-1.0"),
    f"{KERNEL}/sys/fasttrap.h": ("1d3d5a3bafd7c798d3e62f2058ca5d919d464871", "CDDL-1.0"),
    f"{KERNEL.rsplit('/', 1)[0]}/aarch64/sys/fasttrap_isa.h": (
        "d85426edb417a4c6a83cf6b1ff4174ecab95bf87", "CDDL-1.0",
    ),
    f"{KERNEL.rsplit('/', 1)[0]}/intel/sys/fasttrap_isa.h": (
        "9fee8cdb6be06c29bec9a0ba1d5dd66e555f483b", "CDDL-1.0",
    ),
    "sys/cddl/compat/opensolaris/sys/objfs.h": ("3904f4c1ee3ead99a50fc445de1b44c681163cd9", "CDDL-1.0"),
    "sys/contrib/openzfs/include/sys/bitmap.h": ("145c11a9399672999a4b18e5fe72034438344590", None),
}

XO_BLOBS = {
    "contrib/libxo/Copyright": ("94ba75e4ffa2b02fd626ed2313e9d2a0a5318c56", None),
    "contrib/libxo/LICENSE": ("874da7b2d8a8ded0b113931d7156c8c21aeae7b3", None),
    "contrib/libxo/libxo/libxo.c": ("916a111f5af2d658072af8f1cb50baa4e433b32a", "BSD-2-Clause"),
    "contrib/libxo/libxo/xo.h": ("7f37b469b54e279e2e345173098ded7456c9dec2", "BSD-2-Clause"),
    "contrib/libxo/libxo/xo_buf.h": ("c97f722959c5915d13e633be05e73231d371320e", "BSD-2-Clause"),
    "contrib/libxo/libxo/xo_encoder.c": ("5d195e06a2a812fcc922789bb0fb45e4acf81d07", "BSD-2-Clause"),
    "contrib/libxo/libxo/xo_encoder.h": ("bb57194ab03010a9e75c072c694745521001cb93", "BSD-2-Clause"),
    "contrib/libxo/libxo/xo_explicit.h": ("2611cf13ce723720c20dea8c7ac4a0c4ee196693", "BSD-2-Clause"),
}


def git_id(kind, data):
    return hashlib.sha1(f"{kind} {len(data)}\0".encode() + data)


class FreeBsdImportTest(unittest.TestCase):
    def upstream_bytes(self, path, license_id):
        source = path.read_bytes()
        if license_id is None:
            return source
        # Remove exactly one provenance annotation, preserving shebangs and parser syntax.
        if path.suffix in (".y", ".l", ".sh"):
            first, _, source = source.partition(b"\n")
            anchor = first + b"\n"
            self.assertEqual(first, b"#!/bin/sh" if path.suffix == ".sh" else b"%{")
        else:
            anchor = b""
        marker = f"SPDX-License-Identifier: {license_id}".encode()
        if path.suffix == ".sh":
            header = b"# " + marker + b"\n"
        elif path.suffix in (".1", ".5"):
            header = b'.\\" ' + marker + b"\n"
        else:
            header = b"/* " + marker + b" */\n"
        self.assertTrue(source.startswith(header), path)
        return anchor + source[len(header):]

    def test_kernel_engine_and_license_match_the_pinned_freebsd_blobs(self):
        for path, (expected, license_id) in KERNEL_BLOBS.items():
            with self.subTest(path=path):
                source = self.upstream_bytes(ROOT / path, license_id)
                self.assertEqual(git_id("blob", source).hexdigest(), expected)

    def check_trees(self, trees, already_annotated=(), license_id="CDDL-1.0"):
        for path, expected in trees.items():
            with self.subTest(path=path):
                tree = bytearray()
                for entry in sorted((ROOT / path).iterdir()):
                    self.assertTrue(entry.is_file() and not entry.is_symlink(), entry)
                    annotation = None if entry.name in already_annotated else license_id
                    blob = git_id("blob", self.upstream_bytes(entry, annotation))
                    mode = "100755" if entry.stat().st_mode & stat.S_IXUSR else "100644"
                    tree += f"{mode} {entry.name}\0".encode() + blob.digest()
                self.assertEqual(git_id("tree", tree).hexdigest(), expected)

    def test_kernel_glue_matches_the_pinned_freebsd_blobs(self):
        for path, (expected, license_id) in KERNEL_GLUE_BLOBS.items():
            with self.subTest(path=path):
                source = self.upstream_bytes(ROOT / path, license_id)
                self.assertEqual(git_id("blob", source).hexdigest(), expected)

    def test_kernel_isa_matches_the_pinned_freebsd_trees(self):
        self.check_trees(KERNEL_ISA_TREES)

    def test_libdtrace_matches_the_pinned_freebsd_trees(self):
        self.check_trees(LIBRARY_TREES, already_annotated=("dt_oformat.h",))

    def test_libctf_matches_the_pinned_freebsd_sources(self):
        self.check_trees(CTF_TREES)
        header = self.upstream_bytes(ROOT / "sys/sys/ctf.h", None)
        self.assertEqual(
            git_id("blob", header).hexdigest(), "1a724c842fef1dd0e0aabcdc7bdac7be69720a97"
        )

    def test_libelf_matches_the_pinned_freebsd_sources(self):
        self.check_trees(
            ELF_TREES,
            already_annotated=("gelf_chdr.c", "libelf_chdr.c"),
            license_id="BSD-2-Clause",
        )
        for path, (expected, license_id) in ELF_HEADERS.items():
            with self.subTest(path=path):
                source = self.upstream_bytes(ROOT / path, license_id)
                self.assertEqual(git_id("blob", source).hexdigest(), expected)

    def test_dtrace_cli_matches_the_pinned_freebsd_blobs(self):
        for path, expected in CLI_BLOBS.items():
            with self.subTest(path=path):
                source = self.upstream_bytes(ROOT / path, "CDDL-1.0")
                self.assertEqual(git_id("blob", source).hexdigest(), expected)

    def test_d_library_matches_the_pinned_freebsd_blobs(self):
        for path, expected in D_LIBRARY_BLOBS.items():
            with self.subTest(path=path):
                source = self.upstream_bytes(ROOT / path, "CDDL-1.0")
                self.assertEqual(git_id("blob", source).hexdigest(), expected)

    def test_compiler_headers_match_the_pinned_freebsd_blobs(self):
        for path, (expected, license_id) in COMPILER_HEADERS.items():
            with self.subTest(path=path):
                source = self.upstream_bytes(ROOT / path, license_id)
                self.assertEqual(git_id("blob", source).hexdigest(), expected)

    def test_libxo_matches_the_pinned_freebsd_blobs(self):
        for path, (expected, license_id) in XO_BLOBS.items():
            with self.subTest(path=path):
                source = self.upstream_bytes(ROOT / path, license_id)
                self.assertEqual(git_id("blob", source).hexdigest(), expected)


if __name__ == "__main__":
    unittest.main()
