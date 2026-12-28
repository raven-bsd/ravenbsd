# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Unit tests for the K600-132 RC1 extended image builder.

Run with ``PYTHONDONTWRITEBYTECODE=1 python3 tests/boot/0.1.0-ufs-extended-gate/rc1_image_ut.py``.
Every test pins one builder rule that the acceptance rows depend on.
"""

from __future__ import annotations

import hashlib
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import rc1_image as builder  # noqa: E402


def write(path: Path, text: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    return path


def touch(path: Path, data: bytes = b"x", mode: int = 0o644) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    os.chmod(path, mode)
    return path


class GroupTableTest(unittest.TestCase):
    def test_six_tickets_and_seventy_six_unique_packages(self):
        table = builder.group_packages()
        self.assertEqual(
            sorted(table), ["K600-126", "K600-127", "K600-128", "K600-129", "K600-130", "K600-131"]
        )
        names = [name for row in table.values() for name in row]
        self.assertEqual(len(names), 76)
        self.assertEqual(len(set(names)), 76)

    def test_exact_membership_of_two_groups(self):
        table = builder.group_packages()
        self.assertIn("lmdb", table["K600-126"])
        self.assertIn("autoconf", table["K600-126"])
        self.assertNotIn("grep", table["K600-126"])
        self.assertIn("llvm", table["K600-131"])
        self.assertIn("gcc", table["K600-131"])
        self.assertNotIn("sed", table["K600-130"])


class ProfileCompositionTest(unittest.TestCase):
    """The RC1 profile must be the qualified release layer plus the payload."""

    def root(self) -> Path:
        return Path(__file__).resolve().parents[3]

    def test_extended_fragment_link_set_equals_the_release_fragment_set(self):
        root = self.root()
        base = {path.name for path in (root / "profiles" / "0.1.0-ufs.d").glob("*.toml")}
        extended_dir = root / "profiles" / "0.1.0-ufs-extended.d"
        links = {path.name for path in extended_dir.glob("*.toml") if path.is_symlink()}
        self.assertEqual(
            links, base,
            "every qualified release fragment must be linked into the RC1 profile",
        )
        for name in sorted(base):
            link = extended_dir / name
            target = link.resolve()
            self.assertTrue(target.is_file(), f"{link} does not resolve")
            # The base fragment may itself link to a shared Pi/QEMU definition.
            direct = link.parent / link.readlink()
            self.assertEqual(
                direct.parent.resolve() / direct.name,
                root / "profiles" / "0.1.0-ufs.d" / name,
                f"{link} must point at the qualified release fragment",
            )

    def test_boot_profile_matches_the_qualified_release_boot(self):
        root = self.root()

        def entries(name: str) -> tuple:
            import tomli as toml_module

            document = toml_module.loads((root / "profiles" / f"{name}.toml").read_text())
            initfs = document.get("initfs") or {}
            return (
                initfs.get("release"),
                initfs.get("dynamic"),
                [(item["package"], item["path"]) for item in initfs.get("programs") or []],
                [
                    (item["src"], item["path"], item.get("mode"), item.get("generated"))
                    for item in initfs.get("files") or []
                ],
            )

        self.assertEqual(
            entries("0.1.0-ufs-extended-boot"), entries("0.1.0-ufs-boot"),
            "the RC1 bootstrap initfs must equal the qualified release bootstrap",
        )


class EvidenceTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="k600-132-ut-")
        self.prjmgmt = Path(self.tmp.name) / "ravenbsd-prjmgmt"
        self.prjmgmt.mkdir()

    def tearDown(self):
        self.tmp.cleanup()

    def result(self, ticket: str, name: str, rows: list[dict], suite: str | None = None) -> Path:
        path = (
            self.prjmgmt
            / "tickets"
            / "evidence"
            / "artifacts"
            / ticket
            / name
            / "results.json"
        )
        return write(
            path,
            json.dumps(
                {
                    "schema": 1,
                    "suite": suite or builder.GROUP_SUITES[ticket],
                    "packages": rows,
                    "result": "pass",
                }
            ),
        )

    def test_green_deferred_and_missing_split(self):
        self.result(
            "K600-126",
            "run1",
            [
                {"name": "curl", "status": "pass"},
                {"name": "gmp", "status": "fail", "error": "ld.so: symbol not found"},
            ],
        )
        evidence = builder.collect_evidence(self.prjmgmt)
        green = {name for name, _, _ in evidence.green}
        deferred = {name: reason for name, reason, _ in evidence.deferred}
        missing = {name for name, _ in evidence.missing}
        self.assertEqual(green, {"curl"})
        self.assertEqual(deferred, {"gmp": "ld.so: symbol not found"})
        self.assertIn("patch", missing)
        self.assertIn("python3", missing)
        self.assertNotIn("curl", missing)

    def test_newest_result_document_wins(self):
        old = self.result("K600-128", "older", [{"name": "tar", "status": "fail", "error": "old"}])
        new = self.result("K600-128", "newer", [{"name": "tar", "status": "pass"}])
        os.utime(old, (1_000, 1_000))
        os.utime(new, (2_000, 2_000))
        evidence = builder.collect_evidence(self.prjmgmt)
        self.assertIn(("tar", "K600-128"), {(name, ticket) for name, ticket, _ in evidence.green})
        self.assertNotIn("tar", {name for name, _, _ in evidence.deferred})
        self.assertEqual(evidence.results, [new])

    def test_a_document_is_selected_by_its_suite_not_its_file_name(self):
        document = write(
            self.prjmgmt
            / "tickets"
            / "evidence"
            / "artifacts"
            / "K600-127"
            / "guest-run.json",
            json.dumps(
                {
                    "schema": 1,
                    "suite": "group-b",
                    "packages": [
                        {"name": "brotli", "status": "pass"},
                        {"name": "grep", "status": "pass"},
                    ],
                }
            ),
        )
        # a later single-package mutation run must not become the group document
        mutation = write(
            self.prjmgmt
            / "tickets"
            / "evidence"
            / "artifacts"
            / "K600-127"
            / "mutation.json",
            json.dumps(
                {"schema": 1, "suite": "group-b", "packages": [{"name": "brotli", "status": "fail"}]}
            ),
        )
        os.utime(document, (1_000, 1_000))
        os.utime(mutation, (2_000, 2_000))
        evidence = builder.collect_evidence(self.prjmgmt)
        green = {name for name, _, _ in evidence.green}
        self.assertIn("brotli", green)
        self.assertIn("grep", green)
        self.assertEqual(evidence.results, [document])

    def test_a_package_without_a_row_is_missing_not_green(self):
        self.result("K600-131", "run", [{"name": "sed", "status": "pass"}])
        evidence = builder.collect_evidence(self.prjmgmt)
        green = {name for name, _, _ in evidence.green}
        missing = {name for name, _ in evidence.missing}
        self.assertIn("sed", green)
        self.assertIn("gcc", missing)
        self.assertNotIn("gcc", green)

    def test_unsupported_schema_is_a_hard_error(self):
        path = write(
            self.prjmgmt
            / "tickets"
            / "evidence"
            / "artifacts"
            / "K600-129"
            / "run"
            / "results.json",
            json.dumps({"schema": 99, "packages": []}),
        )
        self.assertTrue(path.is_file())
        with self.assertRaises(builder.BuilderError):
            builder.collect_evidence(self.prjmgmt)

    def test_seed_adds_candidates_and_comments_are_ignored(self):
        seed = write(
            Path(self.tmp.name) / "initial-green.tsv",
            "# comment\n\ncurl\tK600-123 seed suite\ngrep\tK600-123 seed suite\n",
        )
        evidence = builder.apply_seed(builder.Evidence(), seed)
        self.assertEqual(
            [(name, source) for name, source, _ in evidence.green],
            [("curl", "seed: K600-123 seed suite"), ("grep", "seed: K600-123 seed suite")],
        )

    def test_seed_row_reported_red_by_a_group_is_a_hard_error(self):
        self.result("K600-127", "run", [{"name": "grep", "status": "fail", "error": "exit 127"}])
        evidence = builder.collect_evidence(self.prjmgmt)
        seed = write(Path(self.tmp.name) / "initial-green.tsv", "grep\tseed\n")
        with self.assertRaises(builder.BuilderError) as raised:
            builder.apply_seed(evidence, seed)
        self.assertIn("K600-127", str(raised.exception))

    def test_malformed_seed_row_is_a_hard_error(self):
        seed = write(Path(self.tmp.name) / "initial-green.tsv", "grep\n")
        with self.assertRaises(builder.BuilderError):
            builder.read_seed(seed)

    def test_declared_deferral_is_added_and_recorded_with_its_ticket(self):
        evidence = builder.apply_deferred(
            builder.Evidence(), [("coreutils", "directio missing", "K600-122")]
        )
        self.assertEqual(evidence.deferred, [("coreutils", "directio missing", "K600-122")])

    def test_a_package_cannot_be_both_staged_and_deferred(self):
        evidence = builder.Evidence(green=[("grep", "seed", Path("x"))])
        with self.assertRaises(builder.BuilderError) as raised:
            builder.apply_deferred(evidence, [("grep", "red", "K600-127")])
        self.assertIn("grep", str(raised.exception))

    def test_malformed_deferral_row_is_a_hard_error(self):
        path = write(Path(self.tmp.name) / "deferred.tsv", "coreutils\tonly two\n")
        with self.assertRaises(builder.BuilderError):
            builder.read_deferred(path)


class ProfilePathsTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="k600-132-ut-")
        self.root = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def test_parent_fragments_and_child_entries_are_inherited(self):
        write(
            self.root / "profiles" / "parent.toml",
            'name = "parent"\n[boot]\ncmdline = "x"\nlog_level = "info"\n',
        )
        write(
            self.root / "profiles" / "parent.d" / "10-a.toml",
            '[[initfs.files]]\nsrc = "a"\npath = "/etc/passwd"\n',
        )
        write(
            self.root / "profiles" / "child.toml",
            'name = "child"\nextends = "parent"\n'
            '[boot]\ncmdline = "x"\nlog_level = "info"\n'
            '[[initfs.programs]]\npackage = "raven-getty"\npath = "/bin/getty"\n',
        )
        write(
            self.root / "profiles" / "child.d" / "20-b.toml",
            '[[initfs.files]]\nsrc = "b"\npath = "/usr/sbin/raven"\n',
        )
        paths = builder.profile_paths(self.root, "child")
        self.assertEqual(paths, {"/etc/passwd", "/bin/getty", "/usr/sbin/raven"})

    def test_two_level_extends_is_rejected(self):
        write(self.root / "profiles" / "a.toml", 'name = "a"\n[boot]\ncmdline = "x"\nlog_level = "info"\n')
        write(
            self.root / "profiles" / "b.toml",
            'name = "b"\nextends = "a"\n[boot]\ncmdline = "x"\nlog_level = "info"\n',
        )
        write(
            self.root / "profiles" / "c.toml",
            'name = "c"\nextends = "b"\n[boot]\ncmdline = "x"\nlog_level = "info"\n',
        )
        with self.assertRaises(builder.BuilderError):
            builder.profile_paths(self.root, "c")


class PlanTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="k600-132-ut-")
        self.root = Path(self.tmp.name)
        self.payload = self.root / "payload"

    def tearDown(self):
        self.tmp.cleanup()

    def test_colliding_directories_are_descended_and_files_injected(self):
        touch(self.payload / "usr" / "bin" / "grep")
        touch(self.payload / "usr" / "share" / "man" / "man1" / "grep.1")
        touch(self.payload / "usr" / "libexec" / "coreutils" / "libstdbuf.so")
        declared = {"/usr/share/man/man1/raven.1", "/usr/libexec/sshd-session"}
        plan = builder.plan_payload(self.root, self.payload, declared)
        self.assertEqual(
            plan.trees,
            [
                ("payload/usr/bin", "/usr/bin"),
                ("payload/usr/libexec/coreutils", "/usr/libexec/coreutils"),
            ],
        )
        self.assertEqual(plan.injected, ["/usr/share/man/man1/grep.1"])
        self.assertEqual(plan.blocked, [])

    def test_payload_file_that_is_a_profile_file_is_blocked(self):
        touch(self.payload / "usr" / "sbin" / "raven", b"payload")
        plan = builder.plan_payload(self.root, self.payload, {"/usr/sbin/raven"})
        self.assertEqual(plan.blocked, [("/usr/sbin/raven", "payload file is also a profile file")])

    def test_a_whole_free_prefix_is_one_tree(self):
        touch(self.payload / "usr" / "bin" / "grep")
        touch(self.payload / "usr" / "bin" / "sed")
        plan = builder.plan_payload(self.root, self.payload, set())
        self.assertEqual(plan.trees, [("payload/usr", "/usr")])

    def test_a_shared_object_without_an_entry_point_is_injected(self):
        # ET_DYN, e_entry 0: raven-elf refuses it in a tree, so the directory
        # cannot be a tree and every file in it is injected.
        header = bytearray(64)
        header[:4] = b"\x7fELF"
        header[16:18] = (3).to_bytes(2, "little")
        touch(self.payload / "usr" / "lib" / "libx.so.1", bytes(header))
        touch(self.payload / "usr" / "lib" / "libx.a", b"!<arch>\n")
        touch(self.payload / "usr" / "lib" / "pkgconfig" / "x.pc", b"x")
        plan = builder.plan_payload(self.root, self.payload, set())
        self.assertEqual(plan.trees, [("payload/usr/lib/pkgconfig", "/usr/lib/pkgconfig")])
        self.assertEqual(
            plan.injected, ["/usr/lib/libx.a", "/usr/lib/libx.so.1"]
        )

    def test_a_pie_executable_does_not_block_its_directory(self):
        header = bytearray(64)
        header[:4] = b"\x7fELF"
        header[16:18] = (3).to_bytes(2, "little")
        header[24:32] = (0x1000).to_bytes(8, "little")
        touch(self.payload / "usr" / "bin" / "tool", bytes(header))
        plan = builder.plan_payload(self.root, self.payload, set())
        self.assertEqual(plan.trees, [("payload/usr", "/usr")])
        self.assertEqual(plan.injected, [])


class MergeTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="k600-132-ut-")
        self.build = Path(self.tmp.name) / "build"
        self.payload = Path(self.tmp.name) / "payload"

    def tearDown(self):
        self.tmp.cleanup()

    def package(self, name: str, files: dict[str, bytes], mode: int = 0o755) -> None:
        for relative, data in files.items():
            touch(self.build / "x86_64" / name / "dest" / relative, data, mode)

    def test_merge_copies_modes_and_counts(self):
        self.package("grep", {"usr/bin/grep": b"grep"})
        self.package("sed", {"usr/bin/sed": b"sed"})
        report = builder.merge_packages(self.build, "x86_64", ["grep", "sed"], self.payload)
        self.assertEqual(report.files, 2)
        self.assertEqual(report.bytes, 7)
        self.assertEqual(oct(os.stat(self.payload / "usr/bin/grep").st_mode & 0o777)[2:], "755")
        self.assertEqual(report.per_package["grep"], {"files": 1, "bytes": 4})

    def test_merge_preserves_a_package_setuid_mode(self):
        self.package("opendoas", {"usr/bin/doas": b"doas"}, mode=0o4755)
        builder.merge_packages(self.build, "x86_64", ["opendoas"], self.payload)
        self.assertEqual(
            os.stat(self.payload / "usr/bin/doas").st_mode & 0o7777, 0o4755
        )

    def test_two_packages_with_different_bytes_at_one_path_is_an_error(self):
        self.package("grep", {"usr/share/info/dir": b"one"})
        self.package("sed", {"usr/share/info/dir": b"two"})
        with self.assertRaises(builder.BuilderError) as raised:
            builder.merge_packages(self.build, "x86_64", ["grep", "sed"], self.payload)
        self.assertIn("/usr/share/info/dir", str(raised.exception))
        self.assertIn("grep", str(raised.exception))
        self.assertIn("sed", str(raised.exception))

    def test_identical_files_are_deduplicated(self):
        self.package("grep", {"usr/share/info/dir": b"same"})
        self.package("sed", {"usr/share/info/dir": b"same"})
        report = builder.merge_packages(self.build, "x86_64", ["grep", "sed"], self.payload)
        self.assertEqual(report.files, 1)
        self.assertEqual(report.bytes, 4)

    def test_a_package_without_a_tree_is_an_error(self):
        with self.assertRaises(builder.BuilderError) as raised:
            builder.merge_packages(self.build, "x86_64", ["grep"], self.payload)
        self.assertIn("grep", str(raised.exception))

    def test_a_package_that_installed_nothing_is_an_error(self):
        (self.build / "x86_64" / "grep" / "dest").mkdir(parents=True)
        with self.assertRaises(builder.BuilderError) as raised:
            builder.merge_packages(self.build, "x86_64", ["grep"], self.payload)
        self.assertIn("installed no file", str(raised.exception))

    def test_a_package_exclusion_leaves_the_tree_and_records_the_reason(self):
        self.package("grep", {"usr/bin/grep": b"grep"})
        (self.build / "x86_64" / "lua" / "dest").mkdir(parents=True)
        report = builder.merge_packages(
            self.build, "x86_64", ["grep", "lua"], self.payload,
            {"lua": "empty install tree with no install step"},
        )
        self.assertEqual(report.files, 1)
        self.assertTrue((self.payload / "usr/bin/grep").is_file())
        self.assertEqual(report.per_package["grep"], {"files": 1, "bytes": 4})
        self.assertNotIn("lua", report.per_package)
        self.assertEqual(
            report.excluded, [("lua", "empty install tree with no install step")]
        )

    def test_a_stale_package_exclusion_is_an_error(self):
        self.package("grep", {"usr/bin/grep": b"grep"})
        with self.assertRaises(builder.BuilderError) as raised:
            builder.merge_packages(
                self.build, "x86_64", ["grep"], self.payload, {"lua": "stale"}
            )
        self.assertIn("lua", str(raised.exception))

    def test_symlinks_are_recreated_relative(self):
        target = self.build / "x86_64" / "grep" / "dest" / "usr" / "bin" / "egrep"
        target.parent.mkdir(parents=True)
        os.symlink("grep", target)
        builder.merge_packages(self.build, "x86_64", ["grep"], self.payload)
        self.assertTrue((self.payload / "usr/bin/egrep").is_symlink())
        self.assertEqual(os.readlink(self.payload / "usr/bin/egrep"), "grep")

    def test_digest_is_stable_across_mtime_and_order(self):
        self.package("grep", {"usr/bin/grep": b"grep"})
        builder.merge_packages(self.build, "x86_64", ["grep"], self.payload)
        first = builder.tree_digest(self.payload)
        os.utime(self.payload / "usr/bin/grep", (1, 1))
        self.assertEqual(first, builder.tree_digest(self.payload))

    def test_declared_exclusion_is_not_staged_and_is_recorded(self):
        self.package("grep", {"usr/share/info/dir": b"one", "usr/bin/grep": b"grep"})
        self.package("gzip", {"usr/share/info/dir": b"two", "usr/bin/gzip": b"gzip"})
        report = builder.merge_packages(
            self.build, "x86_64", ["grep", "gzip"], self.payload,
            {"/usr/share/info/dir": "install-info regenerates the index"},
        )
        self.assertFalse((self.payload / "usr/share/info/dir").exists())
        self.assertEqual(
            report.excluded, [("/usr/share/info/dir", "install-info regenerates the index")]
        )
        self.assertEqual(report.files, 2)

    def test_a_stale_exclusion_is_an_error(self):
        self.package("grep", {"usr/bin/grep": b"grep"})
        with self.assertRaises(builder.BuilderError) as raised:
            builder.merge_packages(
                self.build, "x86_64", ["grep"], self.payload, {"/usr/share/info/dir": "stale"}
            )
        self.assertIn("/usr/share/info/dir", str(raised.exception))


class SpecTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="k600-132-ut-")
        self.spec = Path(self.tmp.name) / "rootfs.toml"

    def tearDown(self):
        self.tmp.cleanup()

    def test_required_size_has_headroom_and_is_page_aligned(self):
        self.assertEqual(builder.required_size(0), 256 * 1024 * 1024)
        size = builder.required_size(300 * 1024 * 1024)
        self.assertGreaterEqual(size, 300 * 1024 * 1024 + 64 * 1024 * 1024)
        self.assertEqual(size % 4096, 0)

    def test_spec_must_match_the_plan_exactly(self):
        plan = builder.PayloadPlan(trees=[("build/rc1/payload/usr/bin", "/usr/bin")])
        write(
            self.spec,
            'size = 268435456\n[[trees]]\nsrc = "build/rc1/payload/usr/bin"\n'
            'path = "/usr/bin"\ngenerated = true\n',
        )
        self.assertEqual(builder.verify_spec(self.spec, plan, 1024), 268435456)
        plan.trees.append(("build/rc1/payload/usr/lib", "/usr/lib"))
        with self.assertRaises(builder.BuilderError) as raised:
            builder.verify_spec(self.spec, plan, 1024)
        self.assertIn("/usr/lib", str(raised.exception))

    def test_spec_size_smaller_than_measured_payload_is_an_error(self):
        plan = builder.PayloadPlan(trees=[])
        write(self.spec, "size = 1048576\n")
        with self.assertRaises(builder.BuilderError) as raised:
            builder.verify_spec(self.spec, plan, 300 * 1024 * 1024)
        self.assertIn("cannot hold", str(raised.exception))

    def test_blocked_plan_never_builds(self):
        plan = builder.PayloadPlan(blocked=[("/usr/sbin/raven", "payload file is also a profile file")])
        write(self.spec, "size = 268435456\n")
        with self.assertRaises(builder.BuilderError):
            builder.verify_spec(self.spec, plan, 0)


class ManifestTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="k600-132-ut-")
        self.root = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def test_packages_tsv_is_sorted_with_a_header(self):
        text = builder.render_packages_tsv(
            [
                {"name": "sed", "version": "4.9", "sha256": "b" * 64, "files": 2},
                {"name": "grep", "version": "3.11", "sha256": "a" * 64, "files": 3},
            ]
        )
        lines = text.splitlines()
        self.assertTrue(lines[0].startswith("#"))
        self.assertEqual(lines[1].split("\t"), ["name", "version", "artifact_sha256", "files"])
        self.assertEqual(lines[2].split("\t")[0], "grep")
        self.assertEqual(lines[3].split("\t")[0], "sed")

    def test_manifest_requires_green_deferred_and_missing(self):
        path = self.root / "manifest.json"
        with self.assertRaises(builder.BuilderError):
            builder.write_manifest(path, {"candidate": "x"})
        builder.write_manifest(
            path, {"candidate": "x", "green": [], "deferred": [], "missing": []}
        )
        document = json.loads(path.read_text())
        self.assertEqual(document["schema"], builder.SCHEMA)

    def test_version_comes_from_the_build_row_and_must_be_built(self):
        results = self.root / "results"
        write(
            results / "x86_64" / "grep.json",
            json.dumps({"name": "grep", "status": "built", "version": "3.11"}),
        )
        self.assertEqual(builder.package_version(results, "x86_64", "grep"), "3.11")
        write(
            results / "x86_64" / "sed.json",
            json.dumps({"name": "sed", "status": "failed", "version": "4.9"}),
        )
        with self.assertRaises(builder.BuilderError):
            builder.package_version(results, "x86_64", "sed")
        with self.assertRaises(builder.BuilderError):
            builder.package_version(results, "x86_64", "tar")

    def test_file_hash_matches_sha256(self):
        path = touch(self.root / "blob", b"abc")
        self.assertEqual(
            builder.sha256_file(path),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        )

    def test_put_argv_installs_root_owned_with_the_built_mode(self):
        argv = builder.put_argv(
            Path("/tool"), Path("/disk.img"), 1024, Path("/src/file"), "/usr/lib/x.so", 0o644
        )
        self.assertEqual(
            argv,
            [
                "/tool", "--offset", "17408", "--size", "1024", "/disk.img", "put",
                "/src/file", "/usr/lib/x.so", "--mode", "644", "--uid", "0", "--gid", "0",
                "--parents",
            ],
        )


class PrivilegeTest(unittest.TestCase):
    """K600-RELEASE-SU-DOAS: the read-only OpenDoas input and its staged mode."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="k600-su-doas-ut-")
        self.root = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def test_staged_doas_carries_the_setuid_mode(self):
        source = touch(
            self.root / "lane/x86_64/opendoas/dest/usr/bin/doas", b"\x7fELFdoas", 0o755
        )
        staged = builder.stage_privilege_tool(self.root, source)
        destination = self.root / builder.PRIVILEGE_DIR / "doas"
        self.assertEqual(destination.read_bytes(), b"\x7fELFdoas")
        self.assertEqual(os.stat(destination).st_mode & 0o7777, 0o4755)
        self.assertEqual(staged["mode"], "4755")
        self.assertEqual(staged["sha256"], hashlib.sha256(b"\x7fELFdoas").hexdigest())

    def test_a_missing_doas_input_is_a_hard_error(self):
        with self.assertRaises(builder.BuilderError):
            builder.stage_privilege_tool(self.root, self.root / "missing/doas")

    def test_an_empty_doas_input_is_a_hard_error(self):
        source = touch(self.root / "doas", b"", 0o4755)
        with self.assertRaises(builder.BuilderError):
            builder.stage_privilege_tool(self.root, source)

    def test_the_extended_profile_stages_doas_and_its_policy(self):
        root = Path(__file__).resolve().parents[3]
        fragment = builder.toml_module.loads(
            (root / "profiles/0.1.0-ufs-extended.d/privilege-doas.toml").read_text()
        )
        files = {item["path"]: item for item in fragment["initfs"]["files"]}
        self.assertEqual(files["/bin/doas"]["src"], "build/rc1/privilege/doas")
        self.assertEqual(files["/bin/doas"]["mode"], 0o4755)
        self.assertEqual(
            files["/etc/doas.conf"]["src"],
            "profiles/0.1.0-ufs-extended.d/privilege-doas.conf",
        )
        self.assertEqual(files["/etc/doas.conf"]["mode"], 0o600)
        conf = (root / "profiles/0.1.0-ufs-extended.d/privilege-doas.conf").read_text()
        rules = [
            line.strip()
            for line in conf.splitlines()
            if line.strip() and not line.lstrip().startswith("#")
        ]
        self.assertEqual(rules, ["permit persist raven as root"])

    def test_the_release_profile_stages_su_setuid(self):
        root = Path(__file__).resolve().parents[3]
        fragment = builder.toml_module.loads(
            (root / "profiles/0.1.0-ufs.d/privilege.toml").read_text()
        )
        programs = {
            item["path"]: item for item in fragment["initfs"].get("programs") or []
        }
        self.assertEqual(programs["/bin/su"]["package"], "su")
        self.assertEqual(programs["/bin/su"]["mode"], 0o4755)


if __name__ == "__main__":
    unittest.main(verbosity=2)
