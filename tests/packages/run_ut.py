#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Unit checks for the guest package smoke runner (no QEMU).

Every check drives one pure rule of the runner: manifest parsing and its hard
errors, dest-relative path validation, argv/script resolution, POSIX quoting of
the command sent over the SSH channel, the tar payload that carries a package
into the guest, per-test verdicts, the result document and the checkpoint/resume
selection.
"""

import io
import json
import os
import pathlib
import struct
import tarfile
import tempfile
import types
import unittest
from pathlib import Path

import run

MANIFEST = """
[[package]]
name = "tar"
files = ["usr/bin/tar"]
suite = [{ command = "make check", status = "not-runnable", reason = "needs a compiler in the guest" }]

[[package.test]]
name = "version"
argv = ["usr/bin/tar", "--version"]
expect_stdout = "tar"
timeout = 60

[[package]]
name = "jq"

[[package.test]]
name = "query"
argv = ["usr/bin/jq", "-r", ".a"]
stdin = "{\\"a\\":7}\\n"
"""


def make_tree(root, files):
    for name, content in files.items():
        path = Path(root) / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)
    return root


def make_elf(needed=(), soname=None, bits=64):
    """A minimal little-endian ELF with a PT_DYNAMIC `DT_NEEDED` table."""
    names = []
    for name in (*needed, *((soname,) if soname else ())):
        if name not in names:
            names.append(name)
    strings = b"\0"
    offsets = {}
    for name in names:
        offsets[name] = len(strings)
        strings += name.encode() + b"\0"
    base = 0x400000
    if bits == 64:
        ehsize, phentsize, dynent = 64, 56, 16
    else:
        ehsize, phentsize, dynent = 52, 32, 8
    str_off = ehsize + 2 * phentsize
    dyn_off = str_off + len(strings)
    tags = [(1, offsets[name]) for name in needed]
    if soname:
        tags.append((14, offsets[soname]))
    tags.extend([(5, None), (10, len(strings)), (0, 0)])
    dynamic = b""
    for tag, value in tags:
        if tag == 5:
            value = base + str_off
        dynamic += struct.pack("<QQ" if bits == 64 else "<II", tag, value)
    total = dyn_off + len(dynamic)
    ident = b"\x7fELF" + bytes([2 if bits == 64 else 1, 1, 1]) + b"\0" * 9
    if bits == 64:
        header = struct.pack(
            "<16sHHIQQQIHHHHHH", ident, 3, 62, 1, base, ehsize, 0, 0,
            ehsize, phentsize, 2, 0, 0, 0,
        )
        load = struct.pack("<IIQQQQQQ", 1, 5, 0, base, base, total, total, 0x1000)
        dyn = struct.pack(
            "<IIQQQQQQ", 2, 6, dyn_off, base + dyn_off, base + dyn_off,
            len(dynamic), len(dynamic), 8,
        )
    else:
        header = struct.pack(
            "<16sHHIIIIIHHHHHH", ident, 3, 3, 1, base, ehsize, 0, 0,
            ehsize, phentsize, 2, 0, 0, 0,
        )
        load = struct.pack("<IIIIIIII", 1, 0, base, base, total, total, 5, 0x1000)
        dyn = struct.pack(
            "<IIIIIIII", 2, dyn_off, base + dyn_off, base + dyn_off,
            len(dynamic), len(dynamic), 6, 4,
        )
    return header + load + dyn + strings + dynamic


def write_elf(path, needed=(), soname=None, bits=64):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(make_elf(needed=needed, soname=soname, bits=bits))
    return path


def link(name, target):
    path = Path(name)
    os.symlink(target, path)
    return path


class ParseManifestTest(unittest.TestCase):
    def test_valid_manifest_round_trip(self):
        packages = run.parse_manifest(MANIFEST)
        self.assertEqual([package.name for package in packages], ["tar", "jq"])
        tar = packages[0]
        self.assertEqual(tar.files, ("usr/bin/tar",))
        self.assertEqual(tar.suite[0].status, "not-runnable")
        self.assertEqual(tar.tests[0].argv, ("usr/bin/tar", "--version"))
        self.assertEqual(tar.tests[0].timeout, 60)
        self.assertIsNone(tar.tests[0].expect_exit)
        jq = packages[1]
        self.assertIsNone(jq.files)
        self.assertEqual(jq.tests[0].stdin, '{"a":7}\n')

    def test_defaults_are_applied(self):
        packages = run.parse_manifest(
            '[[package]]\nname = "sed"\n[[package.test]]\nname = "t"\nargv = ["usr/bin/sed", "-n", "1p"]\n'
        )
        test = packages[0].tests[0]
        self.assertEqual(test.timeout, run.DEFAULT_TEST_TIMEOUT)
        self.assertIsNone(test.expect_exit)
        self.assertIsNone(test.expect_stdout)
        self.assertIsNone(test.stdin)

    def test_duplicate_package_is_rejected(self):
        text = '[[package]]\nname = "a"\n[[package.test]]\nname = "t"\nargv = ["x"]\n'
        with self.assertRaises(run.ManifestError) as caught:
            run.parse_manifest(text + text)
        self.assertIn("duplicate", str(caught.exception))
        self.assertEqual(caught.exception.package, "a")

    def test_package_without_tests_is_rejected(self):
        with self.assertRaises(run.ManifestError) as caught:
            run.parse_manifest('[[package]]\nname = "a"\n')
        self.assertEqual(caught.exception.package, "a")
        self.assertIn("test", str(caught.exception))

    def test_argv_and_script_together_is_rejected(self):
        text = (
            '[[package]]\nname = "a"\n[[package.test]]\nname = "t"\n'
            'argv = ["x"]\nscript = "s.sh"\n'
        )
        with self.assertRaises(run.ManifestError) as caught:
            run.parse_manifest(text)
        self.assertIn("argv", str(caught.exception))
        self.assertEqual(caught.exception.package, "a")

    def test_neither_argv_nor_script_is_rejected(self):
        with self.assertRaises(run.ManifestError):
            run.parse_manifest('[[package]]\nname = "a"\n[[package.test]]\nname = "t"\n')

    def test_empty_argv_is_rejected(self):
        with self.assertRaises(run.ManifestError):
            run.parse_manifest('[[package]]\nname = "a"\n[[package.test]]\nname = "t"\nargv = []\n')

    def test_unknown_suite_status_is_rejected(self):
        text = (
            '[[package]]\nname = "a"\n'
            'suite = [{ command = "x", status = "maybe", reason = "r" }]\n'
            '[[package.test]]\nname = "t"\nargv = ["x"]\n'
        )
        with self.assertRaises(run.ManifestError) as caught:
            run.parse_manifest(text)
        self.assertIn("maybe", str(caught.exception))

    def test_suite_row_needs_command_and_reason(self):
        text = (
            '[[package]]\nname = "a"\n'
            'suite = [{ status = "runnable" }]\n'
            '[[package.test]]\nname = "t"\nargv = ["x"]\n'
        )
        with self.assertRaises(run.ManifestError):
            run.parse_manifest(text)

    def test_empty_name_is_rejected(self):
        with self.assertRaises(run.ManifestError):
            run.parse_manifest('[[package]]\nname = ""\n[[package.test]]\nname = "t"\nargv = ["x"]\n')

    def test_malformed_toml_is_rejected(self):
        with self.assertRaises(run.ManifestError):
            run.parse_manifest('[[package]\nname = "a"\n')

    def test_negative_timeout_is_rejected(self):
        text = '[[package]]\nname = "a"\n[[package.test]]\nname = "t"\nargv = ["x"]\ntimeout = 0\n'
        with self.assertRaises(run.ManifestError):
            run.parse_manifest(text)

    def test_non_string_argv_entry_is_rejected(self):
        with self.assertRaises(run.ManifestError):
            run.parse_manifest('[[package]]\nname = "a"\n[[package.test]]\nname = "t"\nargv = ["x", 3]\n')


class MemberPathTest(unittest.TestCase):
    def test_plain_relative_is_kept(self):
        self.assertEqual(run.normalize_member("usr/bin/tar"), "usr/bin/tar")

    def test_absolute_is_rejected(self):
        with self.assertRaises(run.ManifestError):
            run.normalize_member("/usr/bin/tar")

    def test_parent_escape_is_rejected(self):
        with self.assertRaises(run.ManifestError):
            run.normalize_member("usr/../../etc/passwd")

    def test_empty_is_rejected(self):
        with self.assertRaises(run.ManifestError):
            run.normalize_member("")


class ResolveFilesTest(unittest.TestCase):
    def test_explicit_files_must_exist(self):
        with tempfile.TemporaryDirectory() as root:
            make_tree(root, {"usr/bin/tar": "x"})
            package = run.PackageSpec("tar", ("usr/bin/tar",), (), ())
            self.assertEqual(run.resolve_files(root, package), ["usr/bin/tar"])

    def test_unknown_file_names_package_and_path(self):
        with tempfile.TemporaryDirectory() as root:
            make_tree(root, {"usr/bin/tar": "x"})
            package = run.PackageSpec("tar", ("usr/bin/missing",), (), ())
            with self.assertRaises(run.ManifestError) as caught:
                run.resolve_files(root, package)
            self.assertEqual(caught.exception.package, "tar")
            self.assertEqual(caught.exception.path, "usr/bin/missing")

    def test_default_is_the_whole_dest_tree(self):
        with tempfile.TemporaryDirectory() as root:
            make_tree(root, {"usr/bin/a": "x", "usr/share/b": "y"})
            package = run.PackageSpec("p", None, (), ())
            self.assertEqual(run.resolve_files(root, package), ["usr/bin/a", "usr/share/b"])

    def test_traversal_in_manifest_is_rejected(self):
        with tempfile.TemporaryDirectory() as root:
            make_tree(root, {"usr/bin/a": "x"})
            package = run.PackageSpec("p", ("../etc/passwd",), (), ())
            with self.assertRaises(run.ManifestError):
                run.resolve_files(root, package)


class PayloadTest(unittest.TestCase):
    def test_payload_keeps_modes_and_names(self):
        with tempfile.TemporaryDirectory() as root:
            make_tree(root, {"usr/bin/tool": "#!/bin/brush\necho hi\n"})
            os.chmod(Path(root) / "usr/bin/tool", 0o755)
            package = run.PackageSpec("p", ("usr/bin/tool",), (), ())
            payload = run.build_payload(root, package)
            with tarfile.open(fileobj=io.BytesIO(payload)) as archive:
                members = archive.getnames()
                info = archive.getmember("usr/bin/tool")
                self.assertEqual(members, ["usr/bin/tool"])
                self.assertEqual(info.mode, 0o755)
                self.assertTrue(info.isfile())

    def test_payload_carries_suite_scripts(self):
        with tempfile.TemporaryDirectory() as root, tempfile.TemporaryDirectory() as scripts:
            make_tree(root, {"usr/bin/tool": "x"})
            script = Path(scripts) / "probe.sh"
            script.write_text("echo probe\n")
            package = run.PackageSpec(
                "p", ("usr/bin/tool",), (),
                (run.TestSpec("t", None, "probe.sh", None, None, None, 30),),
            )
            payload = run.build_payload(root, package, Path(scripts))
            with tarfile.open(fileobj=io.BytesIO(payload)) as archive:
                names = archive.getnames()
                self.assertIn(run.SUITE_DIR + "/probe.sh", names)
                self.assertEqual(archive.getmember(run.SUITE_DIR + "/probe.sh").mode, 0o755)

    def test_missing_script_is_reported(self):
        with tempfile.TemporaryDirectory() as root, tempfile.TemporaryDirectory() as scripts:
            make_tree(root, {"usr/bin/tool": "x"})
            package = run.PackageSpec(
                "p", None, (), (run.TestSpec("t", None, "absent.sh", None, None, None, 30),)
            )
            with self.assertRaises(run.ManifestError):
                run.build_payload(root, package, Path(scripts))


class QuoteTest(unittest.TestCase):
    def test_plain_word(self):
        self.assertEqual(run.shquote("usr/bin/tar"), "'usr/bin/tar'")

    def test_single_quote_is_escaped(self):
        self.assertEqual(run.shquote("a'b"), "'a'\\''b'")

    def test_shell_metacharacters_are_inert(self):
        hostile = "$(touch /tmp/pwn)`id`;rm -rf /&|>\"\\'q"
        quoted = run.shquote(hostile)
        self.assertEqual(quoted, "'" + hostile.replace("'", "'\\''") + "'")
        self.assertEqual(run.sh_unquote(quoted), hostile)

    def test_newline_stays_inside_the_quotes(self):
        hostile = "a\nb"
        quoted = run.shquote(hostile)
        self.assertEqual(quoted, "'a\nb'")
        self.assertEqual(run.sh_unquote(quoted), hostile)

    def test_url_with_query_survives(self):
        url = "http://127.0.0.1:8080/x?a=1&b=2;c"
        self.assertEqual(run.sh_unquote(run.shquote(url)), url)


class SinkCommandTest(unittest.TestCase):
    def test_sink_runs_on_the_exec_path(self):
        # The transfer replaces the login shell, so cat inherits the session's
        # readiness event and blocking standard descriptors (K600-135).
        self.assertEqual(run.sink_command("/tmp/k600-x.tar"), "exec cat > '/tmp/k600-x.tar'")

    def test_sink_quotes_the_spool_path(self):
        hostile = "/tmp/a b'c;rm -rf /"
        command = run.sink_command(hostile)
        self.assertTrue(command.startswith("exec cat > '"))
        self.assertEqual(run.sh_unquote(command[len("exec cat > "):]), hostile)

    def test_extract_changes_directory_instead_of_using_dash_c(self):
        command = run.extract_command("/opt/k600/_tools/tar", "/tmp/k600-jq.tar", "/opt/k600/jq")
        self.assertEqual(
            command,
            "mkdir -p '/opt/k600/jq' && cd '/opt/k600/jq' && "
            "'/opt/k600/_tools/tar' -xm --no-same-owner -f '/tmp/k600-jq.tar' && rm -f '/tmp/k600-jq.tar'",
        )
        self.assertNotIn(" -C ", command)

    def test_extract_does_not_restore_mtimes(self):
        # utime currently returns EFAULT in the guest; the round trip asserts
        # contents, not file times, so extraction keeps tar's -m.
        self.assertIn(" -xm ", run.extract_command("tar", "s", "r"))


class CommandTest(unittest.TestCase):
    def test_argv_runs_under_the_package_root(self):
        test = run.TestSpec("t", ("usr/bin/jq", "-r", ".a"), None, None, None, None, 30)
        command = run.guest_command("/opt/k600/jq", test)
        self.assertTrue(command.startswith("cd '/opt/k600/jq' && "))
        self.assertIn("PKG_ROOT='/opt/k600/jq'", command)
        self.assertIn("'usr/bin/jq' '-r' '.a'", command)

    def test_absolute_argv_is_kept(self):
        test = run.TestSpec("t", ("/bin/brush", "-c", "echo x"), None, None, None, None, 30)
        self.assertIn("'/bin/brush' '-c' 'echo x'", run.guest_command("/opt/k600/p", test))

    def test_script_runs_with_the_guest_shell(self):
        test = run.TestSpec("t", None, "probe.sh", None, None, None, 30)
        command = run.guest_command("/opt/k600/p", test)
        self.assertIn(run.GUEST_SHELL, command)
        self.assertIn("/opt/k600/p/" + run.SUITE_DIR + "/probe.sh", command)

    def test_stdin_is_utf8_bytes(self):
        test = run.TestSpec("t", ("x",), None, '{"a":1}\n', None, None, 30)
        self.assertEqual(run.test_stdin(test), b'{"a":1}\n')
        self.assertIsNone(run.test_stdin(run.TestSpec("t", ("x",), None, None, None, None, 30)))


class VerdictTest(unittest.TestCase):
    def verdict(self, exit_code, stdout, expect_exit=None, expect_stdout=None):
        return run.test_verdict(exit_code, stdout, expect_exit, expect_stdout)

    def test_zero_exit_passes(self):
        self.assertEqual(self.verdict(0, "ok\n"), "pass")

    def test_nonzero_exit_fails(self):
        self.assertEqual(self.verdict(2, ""), "fail")

    def test_expected_exit_is_honoured(self):
        self.assertEqual(self.verdict(1, "", 1), "pass")
        self.assertEqual(self.verdict(0, "", 1), "fail")

    def test_expected_stdout_is_a_substring(self):
        self.assertEqual(self.verdict(0, "a 42 b", None, "42"), "pass")
        self.assertEqual(self.verdict(0, "41", None, "42"), "fail")

    def test_empty_expectation_is_not_a_wildcard(self):
        self.assertEqual(self.verdict(0, "x", None, ""), "pass")

    def test_signal_exit_fails(self):
        self.assertEqual(self.verdict(-9, ""), "fail")


class ResultDocumentTest(unittest.TestCase):
    def package(self, status="pass"):
        test = {
            "name": "t", "command": "x", "exit": 0, "expected_exit": 0,
            "status": status, "duration_s": 0.1,
            "stdout_tail": "ok", "stderr_tail": "",
        }
        return {"name": "p", "files": ["usr/bin/x"], "status": status, "tests": [test]}

    def test_document_has_the_required_fields(self):
        document = run.result_document(
            candidate="abc", image={"path": "x", "sha256": "00"},
            packages=[self.package()], uncovered=["zlib"], boots=1,
            mode="stage", suite="seed",
        )
        encoded = json.dumps(document)
        for field in ("candidate", "image", "packages", "uncovered", "tests", "stdout_tail"):
            self.assertIn(field, encoded)
        self.assertEqual(document["result"], "pass")
        self.assertEqual(document["uncovered"], ["zlib"])

    def test_any_failed_package_makes_the_run_fail(self):
        document = run.result_document(
            candidate="abc", image={}, packages=[self.package("pass"), self.package("fail")],
            uncovered=[], boots=1, mode="stage", suite="seed",
        )
        self.assertEqual(document["result"], "fail")

    def test_aborted_run_is_not_green(self):
        document = run.result_document(
            candidate="abc", image={}, packages=[], uncovered=[], boots=1,
            mode="stage", suite="seed", error="bootstrap tar binary missing",
        )
        self.assertEqual(document["result"], "fail")
        self.assertEqual(document["error"], "bootstrap tar binary missing")

    def test_tail_is_bounded(self):
        text = "x" * (run.TAIL_LIMIT + 500)
        self.assertEqual(len(run.tail(text)), run.TAIL_LIMIT)
        self.assertEqual(run.tail("short"), "short")

    def test_document_is_written_atomically(self):
        with tempfile.TemporaryDirectory() as out:
            path = os.path.join(out, "results.json")
            run.write_json(path, {"a": 1})
            self.assertEqual(json.loads(Path(path).read_text()), {"a": 1})
            self.assertEqual(sorted(os.listdir(out)), ["results.json"])


class CheckpointTest(unittest.TestCase):
    def test_completed_packages_are_only_the_green_ones(self):
        previous = {
            "packages": [
                {"name": "tar", "status": "pass"},
                {"name": "jq", "status": "fail"},
                {"name": "sed", "status": "error"},
            ]
        }
        self.assertEqual(run.completed_packages(previous), {"tar"})

    def test_missing_document_resumes_nothing(self):
        self.assertEqual(run.completed_packages(None), set())

    def test_selection_skips_completed_rows(self):
        packages = [
            run.PackageSpec("tar", None, (), (run.TestSpec("t", ("x",), None, None, None, None, 30),)),
            run.PackageSpec("jq", None, (), (run.TestSpec("t", ("x",), None, None, None, None, 30),)),
        ]
        remaining = run.select_packages(packages, {"tar"}, None)
        self.assertEqual([package.name for package in remaining], ["jq"])

    def test_explicit_package_selection(self):
        packages = [
            run.PackageSpec("tar", None, (), (run.TestSpec("t", ("x",), None, None, None, None, 30),)),
            run.PackageSpec("jq", None, (), (run.TestSpec("t", ("x",), None, None, None, None, 30),)),
        ]
        self.assertEqual([p.name for p in run.select_packages(packages, set(), ["jq"])], ["jq"])
        with self.assertRaises(run.ManifestError):
            run.select_packages(packages, set(), ["sed"])


class CoverageTest(unittest.TestCase):
    def test_built_rows_without_an_entry_are_uncovered(self):
        packages = [run.PackageSpec("tar", None, (), (run.TestSpec("t", ("x",), None, None, None, None, 30),))]
        self.assertEqual(run.uncovered_rows(["jq", "tar", "zlib"], packages), ["jq", "zlib"])

    def test_full_coverage_is_empty(self):
        packages = [run.PackageSpec("tar", None, (), (run.TestSpec("t", ("x",), None, None, None, None, 30),))]
        self.assertEqual(run.uncovered_rows(["tar"], packages), [])

    def test_built_rows_come_from_non_empty_dest_trees(self):
        with tempfile.TemporaryDirectory() as tree:
            make_tree(tree, {"tar/dest/usr/bin/tar": "x", "jq/dest/.keep": ""})
            Path(tree, "sed/dest").mkdir(parents=True)
            self.assertEqual(run.built_rows(tree), ["jq", "tar"])

    def test_built_rows_ignore_unreadable_subtrees(self):
        # A build tree is shared input: a sibling lane may rebuild a package while
        # the pool is scanned. A directory that cannot be read is not a crash.
        if os.geteuid() == 0:
            self.skipTest("root can read a mode-000 directory")
        with tempfile.TemporaryDirectory() as tree:
            make_tree(tree, {"tar/dest/usr/bin/tar": "x"})
            locked = Path(tree, "openldap/dest/etc/openldap/schema")
            locked.mkdir(parents=True)
            (locked / "core.ldif").write_text("x")
            locked.chmod(0)
            try:
                self.assertEqual(run.built_rows(tree), ["tar"])
            finally:
                locked.chmod(0o755)

    def test_built_rows_count_a_symlinked_directory(self):
        with tempfile.TemporaryDirectory() as tree:
            dest = Path(tree, "vim/dest")
            dest.mkdir(parents=True)
            os.symlink("/nonexistent/target", dest / "usr")
            self.assertEqual(run.built_rows(tree), ["vim"])

    def test_built_rows_survive_a_tree_removed_during_the_scan(self):
        # The shared build tree is rebuilt by other lanes: a directory listed by
        # the scan can be gone before it is entered. That must not abort the run.
        with tempfile.TemporaryDirectory() as tree:
            make_tree(tree, {"tar/dest/usr/bin/tar": "x"})
            vanishing = Path(tree, "openldap/dest/etc/openldap/schema")
            vanishing.mkdir(parents=True)
            (vanishing / "core.ldif").write_text("x")
            real_scandir = os.scandir
            real_accessor_scandir = pathlib._NormalAccessor.scandir

            def racing_scandir(path):
                if Path(path) == vanishing:
                    raise FileNotFoundError(2, "No such file or directory", str(path))
                return real_scandir(path)

            def racing_accessor_scandir(accessor, path):
                if Path(path) == vanishing:
                    raise FileNotFoundError(2, "No such file or directory", str(path))
                return real_accessor_scandir(path)

            os.scandir = racing_scandir
            pathlib._NormalAccessor.scandir = racing_accessor_scandir
            try:
                self.assertEqual(run.built_rows(tree), ["tar"])
            finally:
                os.scandir = real_scandir
                pathlib._NormalAccessor.scandir = real_accessor_scandir


class ManifestFileTest(unittest.TestCase):
    def test_load_reads_the_suite_file(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "suites" / "seed.toml"
            path.parent.mkdir(parents=True)
            path.write_text(MANIFEST)
            self.assertEqual([p.name for p in run.load_manifest(path)], ["tar", "jq"])

    def test_missing_suite_names_the_path(self):
        with self.assertRaises(run.ManifestError) as caught:
            run.load_manifest("/nonexistent/seed.toml")
        self.assertIn("seed.toml", str(caught.exception))


class ElfInfoTest(unittest.TestCase):
    def test_needed_sonames_and_soname_are_read(self):
        info = run.elf_info(make_elf(needed=("libz.so.1", "libc.so.1"), soname="libfoo.so.1"))
        self.assertEqual(info.needed, ("libz.so.1", "libc.so.1"))
        self.assertEqual(info.soname, "libfoo.so.1")

    def test_elf_without_dynamic_needs_is_empty(self):
        info = run.elf_info(make_elf(needed=(), soname=None))
        self.assertEqual(info.needed, ())
        self.assertIsNone(info.soname)

    def test_32_bit_elf_is_parsed(self):
        info = run.elf_info(make_elf(needed=("libz.so.1",), soname="libfoo.so.1", bits=32))
        self.assertEqual(info.needed, ("libz.so.1",))
        self.assertEqual(info.soname, "libfoo.so.1")

    def test_non_elf_is_not_claimed_as_elf(self):
        self.assertFalse(run.is_elf(b"#!/bin/brush\n"))
        self.assertTrue(run.is_elf(make_elf()))

    def test_truncated_header_is_an_error(self):
        with self.assertRaises(run.ElfError):
            run.elf_info(b"\x7fELF" + b"\0" * 10)

    def test_truncated_dynamic_table_is_an_error(self):
        data = make_elf(needed=("libz.so.1",))
        with self.assertRaises(run.ElfError):
            run.elf_info(data[:-8])


class GuestLibraryTest(unittest.TestCase):
    def test_listing_maps_each_name_to_its_directory(self):
        text = "D:/lib\nlibc.so.1\nD:/usr/lib\nlibssl.so.3\nD:/usr/local/lib\n"
        self.assertEqual(
            run.parse_guest_libraries(text),
            {"libc.so.1": "/usr/lib/libc.so.1", "libssl.so.3": "/usr/lib/libssl.so.3"},
        )

    def test_blank_lines_and_the_first_directory_win(self):
        text = "D:/lib\n\nlibz.so.1\nD:/usr/lib\nlibz.so.1\n"
        self.assertEqual(run.parse_guest_libraries(text), {"libz.so.1": "/lib/libz.so.1"})


def make_pool(root):
    """A pool where the app row owns libfoo and the zlib row provides libz."""
    root = Path(root)
    write_elf(root / "app/dest/usr/bin/app",
              needed=("libfoo.so.1", "libz.so.1", "libc.so.1"))
    write_elf(root / "app/dest/usr/lib/libfoo.so.1.2",
              needed=("libz.so.1",), soname="libfoo.so.1")
    link(root / "app/dest/usr/lib/libfoo.so.1", "libfoo.so.1.2")
    write_elf(root / "zlib/dest/usr/lib/libz.so.1.3.1",
              needed=("libc.so.1",), soname="libz.so.1")
    link(root / "zlib/dest/usr/lib/libz.so.1", "libz.so.1.3.1")


def resolve(tree, staged=("usr/bin/app",), guest=None):
    package = run.PackageSpec("app", tuple(staged), (), ())
    return run.resolve_runtime(
        tree, package, list(staged),
        {"libc.so.1": "/usr/lib/libc.so.1"} if guest is None else guest,
    )


class RuntimeClosureTest(unittest.TestCase):
    def test_pool_own_dest_and_guest_base_are_resolved(self):
        with tempfile.TemporaryDirectory() as tree:
            make_pool(tree)
            closure = resolve(tree)
            rows = {row.soname: row for row in closure.rows}
            self.assertEqual(set(rows), {"libfoo.so.1", "libz.so.1", "libc.so.1"})
            self.assertEqual(rows["libfoo.so.1"].provider, "app")
            self.assertEqual(rows["libz.so.1"].provider, "zlib")
            self.assertEqual(rows["libz.so.1"].member, "usr/lib/libz.so.1")
            self.assertEqual(rows["libz.so.1"].staged, "/lib/libz.so.1")
            self.assertEqual(rows["libz.so.1"].sha256, run.sha256_file(
                Path(tree) / "zlib/dest/usr/lib/libz.so.1.3.1"))
            self.assertEqual(rows["libc.so.1"].provider, "@guest")
            self.assertEqual(rows["libc.so.1"].member, "/usr/lib/libc.so.1")
            self.assertIsNone(rows["libc.so.1"].staged)
            self.assertEqual(
                dict(closure.files),
                {
                    "libfoo.so.1": Path(tree) / "app/dest/usr/lib/libfoo.so.1.2",
                    "libz.so.1": Path(tree) / "zlib/dest/usr/lib/libz.so.1.3.1",
                },
            )

    def test_the_package_own_dest_wins_over_another_row(self):
        with tempfile.TemporaryDirectory() as tree:
            make_pool(tree)
            write_elf(Path(tree) / "aaa/dest/usr/lib/libfoo.so.9",
                      soname="libfoo.so.1")
            link(Path(tree) / "aaa/dest/usr/lib/libfoo.so.1", "libfoo.so.9")
            rows = {row.soname: row for row in resolve(tree).rows}
            self.assertEqual(rows["libfoo.so.1"].provider, "app")

    def test_missing_provider_names_package_and_soname(self):
        with tempfile.TemporaryDirectory() as tree:
            write_elf(Path(tree) / "app/dest/usr/bin/app",
                      needed=("libmissing.so.9",))
            with self.assertRaises(run.ManifestError) as caught:
                resolve(tree, guest={})
            self.assertEqual(caught.exception.package, "app")
            self.assertIn("libmissing.so.9", str(caught.exception))

    def test_dependency_cycle_terminates_with_both_rows(self):
        with tempfile.TemporaryDirectory() as tree:
            root = Path(tree)
            write_elf(root / "app/dest/usr/bin/app", needed=("liba.so.1",))
            write_elf(root / "liba/dest/usr/lib/liba.so.1.0",
                      needed=("libb.so.1",), soname="liba.so.1")
            link(root / "liba/dest/usr/lib/liba.so.1", "liba.so.1.0")
            write_elf(root / "libb/dest/usr/lib/libb.so.1.0",
                      needed=("liba.so.1",), soname="libb.so.1")
            link(root / "libb/dest/usr/lib/libb.so.1", "libb.so.1.0")
            rows = {row.soname: row for row in resolve(tree, guest={}).rows}
            self.assertEqual(set(rows), {"liba.so.1", "libb.so.1"})

    def test_a_soname_needed_twice_is_staged_once(self):
        with tempfile.TemporaryDirectory() as tree:
            root = Path(tree)
            write_elf(root / "app/dest/usr/bin/app",
                      needed=("liba.so.1", "libb.so.1"))
            write_elf(root / "liba/dest/usr/lib/liba.so.1.0",
                      needed=("libz.so.1",), soname="liba.so.1")
            link(root / "liba/dest/usr/lib/liba.so.1", "liba.so.1.0")
            write_elf(root / "libb/dest/usr/lib/libb.so.1.0",
                      needed=("libz.so.1",), soname="libb.so.1")
            link(root / "libb/dest/usr/lib/libb.so.1", "libb.so.1.0")
            write_elf(root / "zlib/dest/usr/lib/libz.so.1.3.1",
                      soname="libz.so.1")
            link(root / "zlib/dest/usr/lib/libz.so.1", "libz.so.1.3.1")
            closure = resolve(tree, guest={})
            self.assertEqual([row.soname for row in closure.rows].count("libz.so.1"), 1)
            self.assertEqual(len(dict(closure.files)), 3)

    def test_provider_in_usr_lib64_is_resolved(self):
        with tempfile.TemporaryDirectory() as tree:
            root = Path(tree)
            write_elf(root / "app/dest/usr/bin/app", needed=("libgcc_s.so.1",))
            write_elf(root / "gcc/dest/usr/lib64/libgcc_s.so.1",
                      soname="libgcc_s.so.1")
            rows = {row.soname: row for row in resolve(tree, guest={}).rows}
            self.assertEqual(rows["libgcc_s.so.1"].provider, "gcc")
            self.assertEqual(rows["libgcc_s.so.1"].member, "usr/lib64/libgcc_s.so.1")

    def test_a_library_in_the_payload_is_also_staged_for_the_loader(self):
        # The package root is not a loader default directory, and the image's
        # loader ignores all but the first LD_LIBRARY_PATH entry, so an own
        # library is staged into the one directory too.
        with tempfile.TemporaryDirectory() as tree:
            make_pool(tree)
            closure = resolve(
                tree, staged=("usr/bin/app", "usr/lib/libfoo.so.1")
            )
            rows = {row.soname: row for row in closure.rows}
            self.assertIn("libfoo.so.1", dict(closure.files))
            self.assertEqual(rows["libfoo.so.1"].staged, "/lib/libfoo.so.1")

    def test_soname_of_a_versioned_file_without_a_symlink_resolves(self):
        with tempfile.TemporaryDirectory() as tree:
            root = Path(tree)
            write_elf(root / "app/dest/usr/bin/app", needed=("libfoo.so.1",))
            write_elf(root / "foo/dest/usr/lib/libfoo.so.1.2", soname="libfoo.so.1")
            rows = {row.soname: row for row in resolve(tree, guest={}).rows}
            self.assertEqual(rows["libfoo.so.1"].provider, "foo")
            self.assertEqual(rows["libfoo.so.1"].member, "usr/lib/libfoo.so.1.2")

    def test_non_elf_staged_members_add_nothing(self):
        with tempfile.TemporaryDirectory() as tree:
            make_tree(tree, {"app/dest/usr/bin/probe": "#!/bin/brush\necho ok\n"})
            self.assertEqual(resolve(tree, staged=("usr/bin/probe",), guest={}).rows, ())


class LibraryPayloadTest(unittest.TestCase):
    def test_payload_is_flat_named_by_soname(self):
        with tempfile.TemporaryDirectory() as root:
            first = write_elf(Path(root) / "libz.so.1.3.1", soname="libz.so.1")
            second = write_elf(Path(root) / "libc++.so.1.0", soname="libc++.so.1")
            payload = run.build_library_payload(
                {"libz.so.1": first, "libc++.so.1": second}
            )
            with tarfile.open(fileobj=io.BytesIO(payload)) as archive:
                self.assertEqual(archive.getnames(), ["libc++.so.1", "libz.so.1"])
                self.assertEqual(archive.getmember("libz.so.1").mode, 0o755)
                self.assertEqual(archive.getmember("libz.so.1").uid, 0)


class LibraryPathTest(unittest.TestCase):
    def test_path_is_the_one_staged_loader_directory(self):
        self.assertEqual(run.library_path("/opt/k600/app"), "/lib")

    def test_command_sets_the_library_path(self):
        test = run.TestSpec("t", ("usr/bin/app",), None, None, None, None, 30)
        command = run.guest_command(
            "/opt/k600/app", test, run.library_path("/opt/k600/app")
        )
        self.assertIn("LD_LIBRARY_PATH='/lib'", command)

    def test_command_without_a_library_path_has_no_export(self):
        test = run.TestSpec("t", ("usr/bin/app",), None, None, None, None, 30)
        self.assertNotIn("LD_LIBRARY_PATH", run.guest_command("/", test))

    def test_spool_is_on_the_ufs_root_not_the_ramfs(self):
        self.assertEqual(run.spool_path("python3"), "/opt/k600/_spool/python3.tar")
        self.assertEqual(
            run.spool_path("python3-libs"), "/opt/k600/_spool/python3-libs.tar"
        )
        self.assertFalse(run.spool_path("cmake").startswith("/tmp/"))

    def test_large_payload_gets_a_proportional_extraction_cap(self):
        self.assertEqual(run.extraction_timeout(1 << 20), 120)
        self.assertGreater(run.extraction_timeout(24 << 20), 120)


class RuntimeDocumentTest(unittest.TestCase):
    def test_runtime_document_records_the_exact_closure(self):
        with tempfile.TemporaryDirectory() as tree:
            make_pool(tree)
            package = run.PackageSpec("app", ("usr/bin/app",), (), ())
            closure = run.resolve_runtime(
                tree, package, ["usr/bin/app"], {"libc.so.1": "/usr/lib/libc.so.1"}
            )
            document = run.runtime_document(closure, "/opt/k600/app")
        self.assertEqual(document["library_path"], run.library_path("/opt/k600/app"))
        rows = {row["soname"]: row for row in document["closure"]}
        self.assertEqual(rows["libz.so.1"]["provider"], "zlib")
        self.assertEqual(rows["libz.so.1"]["staged"], "/lib/libz.so.1")
        self.assertIsNone(rows["libc.so.1"]["staged"])

    def test_result_document_keeps_the_runtime_closure(self):
        runtime = {"library_path": "/opt/k600/app/usr/lib", "closure": [
            {"soname": "libz.so.1", "provider": "zlib", "member": "usr/lib/libz.so.1",
             "sha256": "00", "staged": "usr/lib/libz.so.1"},
        ]}
        package = {"name": "app", "status": "pass", "tests": [], "runtime": runtime}
        document = run.result_document(
            candidate="abc", image={}, packages=[package], uncovered=[], boots=1,
            mode="stage", suite="group-a",
        )
        self.assertEqual(
            document["packages"][0]["runtime"]["closure"][0]["provider"], "zlib"
        )


class GroupLibraryPathTest(unittest.TestCase):
    def test_group_scripts_preserve_the_runner_library_path(self):
        scripts = sorted(run.SCRIPTS.glob("group-*/*.sh"))
        self.assertTrue(scripts, "no group scripts found")
        for script in scripts:
            for number, line in enumerate(script.read_text().splitlines(), 1):
                if line.startswith("export LD_LIBRARY_PATH="):
                    self.assertIn(
                        "${LD_LIBRARY_PATH:", line,
                        f"{script}:{number} overwrites the runner path",
                    )
                    self.assertIn("$PKG_ROOT/usr/lib", line, f"{script}:{number}")


class TestChannelLossTest(unittest.TestCase):
    def test_a_lost_channel_is_a_transport_error_not_a_test_verdict(self):
        class FakeGuest:
            def ssh(self, command, payload, timeout):
                return 255, b"", b"Connection timed out during banner exchange\r\n"

        runner = run.Runner(types.SimpleNamespace(mode="stage"), gate=None)
        runner.guest = FakeGuest()
        package = run.PackageSpec(
            "p", None, (), (run.TestSpec("t", ("usr/bin/x",), None, None, None, None, 30),)
        )
        with self.assertRaises(run.ManifestError) as caught:
            runner.run_test(package, package.tests[0])
        self.assertEqual(caught.exception.package, "p")
        self.assertTrue(run.transport_failure(caught.exception))


class TransportFailureTest(unittest.TestCase):
    def test_channel_and_ufs_errors_are_transport(self):
        for text in (
            "curl: chunk transfer failed: exit=255 stderr=b'kex_exchange_identification'",
            "autoconf: spool append failed: Input/output error (os error 5)",
            "guest lost: [Errno 32] Broken pipe",
            "runtime closure extraction failed (exit 2)",
        ):
            self.assertTrue(run.transport_failure(text), text)

    def test_package_failure_is_not_transport(self):
        for text in (
            "app: no provider for `libx.so.1` in the package pool or the guest image",
            "empty dest tree for `lmdb`",
            "usr/bin/curl: missing-runtime: libz.so.1",
            None,
            "",
        ):
            self.assertFalse(run.transport_failure(text), text)


if __name__ == "__main__":
    unittest.main(verbosity=2)
