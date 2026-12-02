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
import tarfile
import tempfile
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


if __name__ == "__main__":
    unittest.main(verbosity=2)
