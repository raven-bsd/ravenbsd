#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Unit tests for the K600-122 dynamic guest matrix helpers.

Run with: python3 -m unittest tests/libc/package-lanes/steve/dynamic_guest_ut.py
"""

from __future__ import annotations

import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[3]
sys.path.insert(0, str(HERE))
import dynamic_guest as dg  # noqa: E402


class GroupRowsTest(unittest.TestCase):
    def test_splits_by_row_count(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            rows = []
            for index in range(5):
                path = base / f"r{index}"
                path.write_bytes(b"x")
                rows.append({"name": f"r{index}", "binary": path})
            groups = dg.group_rows(rows, 2, 1 << 20)
            self.assertEqual([len(group) for group in groups], [2, 2, 1])

    def test_splits_by_bytes(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            rows = []
            for index in range(3):
                path = base / f"b{index}"
                path.write_bytes(b"x" * 10)
                rows.append({"name": f"b{index}", "binary": path})
            groups = dg.group_rows(rows, 100, 15)
            self.assertEqual([len(group) for group in groups], [1, 1, 1])

    def test_uses_the_staged_payload_not_only_the_binary(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            rows = []
            for index in range(3):
                path = base / f"p{index}"
                path.write_bytes(b"x")
                rows.append(
                    {"name": f"p{index}", "binary": path, "payload_bytes": 40}
                )
            groups = dg.group_rows(rows, 100, 50)
            self.assertEqual([len(group) for group in groups], [1, 1, 1])


class ScriptTest(unittest.TestCase):
    def test_script_interp_accepts_space_after_hashbang(self):
        with tempfile.NamedTemporaryFile("w", delete=False) as handle:
            handle.write("#! /usr/bin/perl\nprint 1;\n")
            path = Path(handle.name)
        try:
            self.assertTrue(dg.is_script(path))
            self.assertEqual(dg.script_interp(path), "/usr/bin/perl")
        finally:
            path.unlink()

    def test_script_interp_without_space(self):
        with tempfile.NamedTemporaryFile("w", delete=False) as handle:
            handle.write("#!/bin/bash\necho hi\n")
            path = Path(handle.name)
        try:
            self.assertEqual(dg.script_interp(path), "/bin/bash")
        finally:
            path.unlink()

    def test_non_script_has_no_interp(self):
        with tempfile.NamedTemporaryFile("wb", delete=False) as handle:
            handle.write(b"\x7fELF")
            path = Path(handle.name)
        try:
            self.assertFalse(dg.is_script(path))
        finally:
            path.unlink()

    def test_env_shebang_names_the_real_program(self):
        with tempfile.NamedTemporaryFile("w", delete=False) as handle:
            handle.write("#!/usr/bin/env bash\necho hi\n")
            path = Path(handle.name)
        try:
            self.assertEqual(dg.script_interp(path), "/usr/bin/env")
            self.assertEqual(dg.script_program(path), "bash")
        finally:
            path.unlink()

    def test_a_direct_shebang_has_no_env_program(self):
        with tempfile.NamedTemporaryFile("w", delete=False) as handle:
            handle.write("#!/bin/bash\necho hi\n")
            path = Path(handle.name)
        try:
            self.assertIsNone(dg.script_program(path))
        finally:
            path.unlink()

    def test_env_perl_is_named(self):
        with tempfile.NamedTemporaryFile("w", delete=False) as handle:
            handle.write("#!/usr/bin/env perl\nprint 1;\n")
            path = Path(handle.name)
        try:
            self.assertEqual(dg.script_program(path), "perl")
        finally:
            path.unlink()

    def test_ksh_runs_a_command_not_usage(self):
        self.assertIn("-c 'echo k600-ksh-ok'", dg.COMMANDS["ksh"])

    def test_parallel_runs_a_job_not_usage(self):
        self.assertIn("echo ::: a b", dg.COMMANDS["parallel"])

    def test_wget_fetches_over_http_not_help(self):
        # The row-49 acceptance is a real fetch; the default `--help` probe is
        # not the operation the package was built for.
        command = dg.COMMANDS["wget"]
        self.assertNotIn("--help", command)
        self.assertIn("-O -", command)
        self.assertIn(dg.WGET_PROBE_URL, command)

    def test_wget_starts_the_loopback_source_first(self):
        # The UFS pf.conf admits loopback only, so the source fixture has to
        # listen before the client is invoked in the same shell line.
        command = dg.COMMANDS["wget"]
        self.assertIn(dg.WGET_HTTPD, command)
        self.assertLess(command.index(dg.WGET_HTTPD), command.index("{bin}"))


class FakeSerial:
    expect_after = dg.SerialLite.expect_after

    def __init__(self, text: str):
        self.text = text
        self.deadline = time.monotonic() + 60
        self.process = _Exited(0)

    def drain(self) -> None:
        return None


class _Exited:
    returncode = 0

    def __init__(self, code: int = 0):
        self.returncode = code

    def poll(self):
        return 0


class ExpectAfterTest(unittest.TestCase):
    def test_ignores_echo_before_the_offset(self):
        serial = FakeSerial(
            "echo K600-DONE-jq\nraven# real output\nK600-STATUS=127\nK600-DONE-jq\n"
        )
        pos = serial.text.index("K600-STATUS=")
        end = dg.SerialLite.expect_after(
            serial, pos, r"(?m)^K600-DONE-jq$", 1, "test"
        )
        self.assertLess(pos, end)
        self.assertGreater(end, serial.text.index("K600-DONE-jq", pos))

    def test_does_not_match_echo_before_offset(self):
        serial = FakeSerial("K600-STATUS=0\nK600-DONE-x\n")
        end = dg.SerialLite.expect_after(
            serial, 0, r"(?m)^K600-DONE-x$", 1, "test"
        )
        expected = serial.text.index("K600-DONE-x") + len("K600-DONE-x")
        self.assertEqual(end, expected)


class NginxCommandTest(unittest.TestCase):
    def test_nginx_tests_a_real_config_not_help(self):
        # Row 69 accepts a config test, not the usage banner: `-t -c` parses
        # the staged minimal config, creates the pid and lock files and opens
        # the listener; `-v` only prints the version as a secondary check.
        command = dg.COMMANDS["nginx"]
        self.assertNotIn("--help", command)
        self.assertNotIn(" -h", command)
        self.assertIn(" -t", command)
        self.assertIn("-c " + dg.NGINX_CONF, command)
        self.assertTrue((ROOT / dg.NGINX_FIXTURE).is_file())

    def test_nginx_version_runs_before_the_config_test(self):
        # The row's exit status is the last command in the shell line, so the
        # config test must run last; a version banner must not mask a failure.
        command = dg.COMMANDS["nginx"]
        self.assertLess(command.index(" -v"), command.index(" -t"))


class UnboundCommandTest(unittest.TestCase):
    def test_unbound_checks_a_real_config_not_usage(self):
        # Row 53 accepts a config check, not the usage banner: `-h` exits 1
        # and proves nothing about the package's documented operation.
        command = dg.COMMANDS["unbound"]
        self.assertNotIn(" -h", command)
        self.assertNotIn("--help", command)
        self.assertIn(dg.UNBOUND_CONF, command)
        self.assertEqual(dg.BIN_PREF["unbound"], "unbound-checkconf")

    def test_unbound_config_is_staged_next_to_the_binary(self):
        fixture, guest_path = dg.ROW_CONFIGS["unbound"]
        self.assertEqual(guest_path, dg.UNBOUND_CONF)
        config = (ROOT / fixture).read_text(encoding="utf-8")
        self.assertIn("username:", config)
        self.assertIn("chroot:", config)

    def test_find_binary_prefers_the_configured_tool(self):
        # The package carries several sbin tools; the row's documented
        # operation is the config checker, so the `BIN_PREF` choice wins over
        # the package-name fallback when both exist.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sbin = root / "unbound/dest/usr/sbin"
            sbin.mkdir(parents=True)
            (sbin / "unbound").write_bytes(b"\x7fELF")
            (sbin / "unbound-checkconf").write_bytes(b"\x7fELF")
            with mock.patch.object(dg, "OUT_ROOT", root):
                self.assertEqual(dg.find_binary("unbound"), sbin / "unbound-checkconf")


class NsdCommandTest(unittest.TestCase):
    def test_nsd_checks_a_real_config_not_usage(self):
        # Row 54 accepts a configuration check, not the usage banner: the
        # package's documented operation is nsd-checkconf on a config file.
        command = dg.COMMANDS["nsd"]
        self.assertNotIn(" -h", command)
        self.assertNotIn("--help", command)
        self.assertIn(dg.NSD_CONF, command)
        self.assertEqual(dg.BIN_PREF["nsd"], "nsd-checkconf")

    def test_nsd_config_is_staged_next_to_the_binary(self):
        fixture, guest_path = dg.ROW_CONFIGS["nsd"]
        self.assertEqual(guest_path, dg.NSD_CONF)
        config = (ROOT / fixture).read_text(encoding="utf-8")
        self.assertIn("ip-address:", config)
        self.assertIn("username:", config)

    def test_nsd_probe_prints_the_parsed_config(self):
        # nsd-checkconf prints nothing and exits 0 on a valid file, so the
        # probe runs verbose to leave the parsed server options in the serial
        # evidence instead of an empty acknowledgement.
        self.assertIn(" -v", dg.COMMANDS["nsd"])


class TcpdumpCommandTest(unittest.TestCase):
    def test_tcpdump_enumerates_packet_devices_not_usage(self):
        # Row 63 accepts a packet-device operation, not the usage banner:
        # `-D` enumerates the interfaces libpcap can open
        # (`pcap_findalldevs` -> `getifaddrs`), which is the package's
        # documented device probe.
        command = dg.COMMANDS["tcpdump"]
        self.assertNotIn("--help", command)
        self.assertNotIn(" -h", command)
        self.assertIn(" -D", command)

    def test_tcpdump_row_prefers_the_canonical_binary(self):
        # The package installs both `tcpdump` and the versioned
        # `tcpdump.4.99.5`; the row must run the canonical path, not the first
        # directory entry.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bindir = root / "tcpdump/dest/usr/bin"
            bindir.mkdir(parents=True)
            (bindir / "tcpdump.4.99.5").write_bytes(b"\x7fELF")
            (bindir / "tcpdump").write_bytes(b"\x7fELF")
            with mock.patch.object(dg, "OUT_ROOT", root):
                self.assertEqual(dg.find_binary("tcpdump"), bindir / "tcpdump")


class MosquittoCommandTest(unittest.TestCase):
    def test_mosquitto_runs_a_broker_pub_sub_probe_not_usage(self):
        # Row 71 accepts a broker exchange, not the usage banner: the broker
        # starts with the staged loopback config, mosquitto_pub publishes the
        # known message and mosquitto_sub records it before the broker stops.
        command = dg.COMMANDS["mosquitto"]
        self.assertNotIn("--help", command)
        self.assertNotIn("mosquitto_passwd", command)
        self.assertIn(dg.MOSQUITTO_CONF, command)
        self.assertIn("mosquitto_pub", command)
        self.assertIn("mosquitto_sub", command)
        self.assertIn(f" -h {dg.MOSQUITTO_HOST}", command)
        self.assertIn(f" -p {dg.MOSQUITTO_PORT}", command)
        self.assertIn(f" -t {dg.MOSQUITTO_TOPIC}", command)
        self.assertIn(f" -m {dg.MOSQUITTO_MESSAGE}", command)
        self.assertIn(dg.MOSQUITTO_OK, command)

    def test_mosquitto_reads_the_pid_and_message_without_substitution(self):
        # The guest shell returns an empty value for an external command
        # substitution: `A=$(cat file)` leaves A empty while the text reaches
        # the console, so the message check would fail even when the payload
        # arrived.  Read the pid file and the recorded message with the POSIX
        # `read` builtin instead.
        command = dg.COMMANDS["mosquitto"]
        self.assertNotIn("$(cat", command)
        self.assertIn(f"read PID < {dg.MOSQUITTO_PID}", command)
        self.assertIn(f"read MSG < {dg.MOSQUITTO_OK}", command)

    def test_mosquitto_stops_the_broker_after_the_message(self):
        # A daemon left running would leak into the next row on the shared
        # guest; the pid file the config declares is the stop path.
        command = dg.COMMANDS["mosquitto"]
        self.assertIn(dg.MOSQUITTO_PID, command)
        self.assertLess(
            command.index("mosquitto_sub"), command.index("kill")
        )

    def test_mosquitto_config_is_staged_next_to_the_broker(self):
        fixture, guest_path = dg.ROW_CONFIGS["mosquitto"]
        self.assertEqual(guest_path, dg.MOSQUITTO_CONF)
        config = (ROOT / fixture).read_text(encoding="utf-8")
        self.assertIn(f"listener {dg.MOSQUITTO_PORT} {dg.MOSQUITTO_HOST}", config)
        self.assertIn("allow_anonymous true", config)
        self.assertIn(f"pid_file {dg.MOSQUITTO_PID}", config)

    def test_mosquitto_row_stages_the_broker_and_both_clients(self):
        # The broker installs into sbin and the clients into bin; the probe
        # needs all three executables, so the row declares the extra tools.
        self.assertEqual(dg.BIN_PREF["mosquitto"], "mosquitto")
        self.assertEqual(
            dg.ROW_TOOLS["mosquitto"], ("mosquitto_pub", "mosquitto_sub")
        )

    def test_mosquitto_row_prefers_the_broker_over_the_first_client(self):
        # mosquitto_passwd sorts first in usr/bin; the row must run the broker
        # in usr/sbin, not the first executable in the first directory.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sbin = root / "mosquitto/dest/usr/sbin"
            sbin.mkdir(parents=True)
            (sbin / "mosquitto").write_bytes(b"\x7fELF")
            bindir = root / "mosquitto/dest/usr/bin"
            bindir.mkdir(parents=True)
            for tool in ("mosquitto_passwd", "mosquitto_pub", "mosquitto_sub"):
                (bindir / tool).write_bytes(b"\x7fELF")
            with mock.patch.object(dg, "OUT_ROOT", root):
                self.assertEqual(dg.find_binary("mosquitto"), sbin / "mosquitto")
                self.assertEqual(
                    dg.find_installed("mosquitto", "mosquitto_pub"),
                    bindir / "mosquitto_pub",
                )


class TclCommandTest(unittest.TestCase):
    def test_tcl_runs_a_script_file_not_an_invalid_option(self):
        # tclsh8.6 has no -c option.  With -c it finds no startup script,
        # treats the flag as an argument and enters the interactive loop, so
        # the row never exits.  The documented form is `tclsh file`.
        command = dg.COMMANDS["tcl"]
        self.assertNotIn("-c ", command)
        self.assertIn("/tmp/k600.tcl", command)


class BatCommandTest(unittest.TestCase):
    def test_bat_renders_a_file_not_the_help_text(self):
        # The default `--help` probe is a large single write that can hit the
        # guest console EAGAIN seen on rg --help.  Row 147 needs a real,
        # checkable render of /etc/passwd with paging and colour disabled.
        command = dg.COMMANDS["bat"]
        self.assertNotIn("--help", command)
        self.assertIn("--paging=never", command)
        self.assertIn("--color=never", command)
        self.assertIn("/etc/passwd", command)


class ProcpsProbeTest(unittest.TestCase):
    def test_procps_lists_processes_not_help(self):
        # Row 9 needs procps's real process-listing operation; the default
        # `--help` is usage text, not the installed app's documented output.
        self.assertEqual(dg.BIN_PREF["procps-ng"], "ps")
        command = dg.COMMANDS["procps-ng"]
        self.assertNotIn("--help", command)
        self.assertIn("-e", command)
        self.assertIn("pid", command)
        self.assertIn("comm", command)


class RecoveryTest(unittest.TestCase):
    def test_an_earlier_prompt_does_not_prove_the_shell_is_back(self):
        serial = FakeSerial(
            "raven# first command\napplication-specific initialization failed\n% "
        )
        start = len(serial.text)
        self.assertFalse(dg.shell_is_back(serial, start, 1, "tcl"))

    def test_a_fresh_prompt_proves_the_shell_is_back(self):
        serial = FakeSerial("raven# first command\n% ^C\nraven# ")
        start = serial.text.index("% ^C")
        self.assertTrue(dg.shell_is_back(serial, start, 1, "tcl"))


class RowCommandTest(unittest.TestCase):
    def test_environment_stays_on_the_package_binary(self):
        command = dg.binary_command("echo x; {bin} /tmp/t", "/opt/app")
        self.assertNotIn("LD_LIBRARY_PATH=/lib echo", command)
        self.assertIn("echo x; LD_LIBRARY_PATH=/lib /opt/app /tmp/t", command)

    def test_dlopen_rows_take_the_environment_prefix(self):
        command = dg.binary_command("/opt/k600/bin/k600-dlopen /lib/x", "")
        self.assertEqual(
            command, "LD_LIBRARY_PATH=/lib /opt/k600/bin/k600-dlopen /lib/x"
        )

    def test_loader_cause_returns_the_last_diagnostic(self):
        segment = (
            "ld-elf.so.1: cannot load a needed library\n"
            "K600-STATUS=127\n"
            "ld-elf.so.1: relocation failed: non-plt: Undefined(0)\n"
        )
        self.assertEqual(
            dg.loader_cause(segment),
            "ld-elf.so.1: relocation failed: non-plt: Undefined(0)",
        )
        self.assertIsNone(dg.loader_cause("K600-STATUS=0\n"))


class RunpathStagingTest(unittest.TestCase):
    def test_parse_runpaths_keeps_absolute_dirs_and_drops_origin(self):
        text = (
            " 0x000000000000001d (RUNPATH) Library runpath: "
            "[/usr/lib:$ORIGIN/../lib:/opt/x]\n"
            " 0x000000000000001d (RPATH) Library rpath: [/lib]\n"
        )
        self.assertEqual(dg.parse_runpaths(text), ["/usr/lib", "/opt/x", "/lib"])

    def test_parse_runpaths_ignores_unrelated_dynamic_entries(self):
        text = " 0x0000000000000001 (NEEDED) Shared library: [libc.so.1]\n"
        self.assertEqual(dg.parse_runpaths(text), [])

    def test_runtime_dirs_unions_the_binary_and_library_runpaths(self):
        one = Path("/one")
        two = Path("/two")
        runpaths = {one: ["/usr/lib"], two: ["/usr/lib", "/opt/x"]}
        with mock.patch.object(
            dg, "read_runpaths", side_effect=lambda path: runpaths[path]
        ):
            self.assertEqual(dg.runtime_dirs([one, two]), ["/usr/lib", "/opt/x"])

    def test_lib_index_finds_a_nested_shared_object(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            nested = root / "expect/dest/usr/lib/expect5.45.4"
            nested.mkdir(parents=True)
            nested.joinpath("libexpect5.45.4.so").write_bytes(b"x")
            with mock.patch.object(dg, "OUT_ROOT", root):
                self.assertEqual(
                    dg.lib_index()["libexpect5.45.4.so"],
                    nested / "libexpect5.45.4.so",
                )

    def test_find_binary_accepts_a_non_executable_build_tree_elf(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            binary = root / "lua/src/src/lua"
            binary.parent.mkdir(parents=True)
            binary.write_bytes(b"\x7fELF" + b"\0" * 60)
            binary.chmod(0o644)
            with mock.patch.object(dg, "OUT_ROOT", root):
                self.assertEqual(dg.find_binary("lua"), binary)

    def test_raven_artifact_rejects_a_host_linked_binary(self):
        self.assertFalse(
            dg.raven_artifact(
                ["libc.so.6", "libstdc++.so.6"], "/lib64/ld-linux-x86-64.so.2"
            )
        )
        self.assertTrue(dg.raven_artifact(["libc.so.1"], "/usr/libexec/ld-elf.so.1"))
        self.assertTrue(dg.raven_artifact([], None))

    def test_find_binary_accepts_a_build_tree_script(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            script = root / "lmbench/src/bin/lmbench"
            script.parent.mkdir(parents=True)
            script.write_text("#!/bin/sh\necho hi\n")
            with mock.patch.object(dg, "OUT_ROOT", root):
                self.assertEqual(dg.find_binary("lmbench"), script)

    def test_fresh_stage_dir_drops_stale_payload(self):
        with tempfile.TemporaryDirectory() as tmp:
            stage = Path(tmp) / "stage-0"
            stage.mkdir()
            stage.joinpath("stale-lib.so").write_bytes(b"x")
            dg.fresh_stage_dir(stage)
            self.assertEqual(list(stage.iterdir()), [])

    def test_openrsync_copies_a_file_not_usage(self):
        self.assertIn("k600-src", dg.COMMANDS["openrsync"])

    def test_the_base_shell_is_the_image_shell(self):
        self.assertEqual(dg.BASE_SHELL, "/bin/brush")

    def test_redis_uses_the_memory_test_not_usage(self):
        self.assertIn("--test-memory 1", dg.COMMANDS["redis"])


class RubyCommandTest(unittest.TestCase):
    def test_ruby_evaluates_an_expression_not_usage(self):
        # The default `--help` row only prints the interpreter banner.  The
        # acceptance is a real Ruby expression; gems are disabled because the
        # package row stages the interpreter and its shared libraries, not the
        # 1155-file standard library tree, and `puts`/`Integer#+` are core.
        command = dg.COMMANDS["ruby"]
        self.assertNotIn("--help", command)
        self.assertIn("--disable-gems", command)
        self.assertIn("-e 'puts 1 + 1'", command)

    def test_ruby_row_prefers_the_interpreter(self):
        # The package installs many executables whose names sort before
        # `ruby` (bundle, gem, irb, ...); the row must run the interpreter.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bindir = root / "ruby/dest/usr/bin"
            bindir.mkdir(parents=True)
            (bindir / "bundle").write_bytes(b"\x7fELF")
            (bindir / "ruby").write_bytes(b"\x7fELF")
            with mock.patch.object(dg, "OUT_ROOT", root):
                self.assertEqual(dg.find_binary("ruby"), bindir / "ruby")


class BinutilsCommandTest(unittest.TestCase):
    def test_binutils_reads_a_known_elf_not_usage(self):
        # The package installs many tools; without a configured command the row
        # falls back to `addr2line --help`, which only prints usage.  The
        # acceptance is readelf parsing a known guest ELF and printing its
        # header, so the row must name the file and never `--help`.
        command = dg.COMMANDS["binutils"]
        self.assertNotIn("--help", command)
        self.assertIn("-h", command)
        self.assertIn("/usr/lib/libc.so.1", command)

    def test_binutils_row_prefers_readelf(self):
        # `addr2line` sorts before `readelf`, so the fallback would pick the
        # wrong tool even though both are real binutils executables.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bindir = root / "binutils/dest/usr/bin"
            bindir.mkdir(parents=True)
            (bindir / "addr2line").write_bytes(b"\x7fELF")
            (bindir / "readelf").write_bytes(b"\x7fELF")
            with mock.patch.object(dg, "OUT_ROOT", root):
                self.assertEqual(dg.find_binary("binutils"), bindir / "readelf")


class LibpngCommandTest(unittest.TestCase):
    def test_libpng_runs_the_package_pngtest_round_trip(self):
        # Row 114 accepts a real decode/round trip, not the compiler flags the
        # `libpng16-config` tool prints.  The upstream pngtest reads the known
        # image, writes it out again and compares the decoded result.
        command = dg.COMMANDS["libpng"]
        self.assertNotIn("--cflags", command)
        self.assertNotIn("--help", command)
        self.assertIn("{bin}", command)
        self.assertIn(dg.LIBPNG_PNG, command)
        self.assertIn(dg.LIBPNG_OUTPUT, command)
        self.assertIn("-v", command)

    def test_libpng_row_uses_the_built_pngtest_runner(self):
        # The package installs only `libpng16-config`; the decode is done by the
        # pngtest compiled against the built libpng16, so the row binary must be
        # that staged runner rather than the config tool.
        with tempfile.TemporaryDirectory() as tmp:
            runner = Path(tmp) / "pngtest"
            runner.write_bytes(b"\x7fELF" + b"\0" * 60)
            with mock.patch.object(dg, "collect_libs", return_value=([], [])):
                row = dg.probe_row("libpng", {}, runner)
        self.assertEqual(row["binary"], runner)
        self.assertEqual(row["mode"], "exec")
        self.assertEqual(row["argv"], dg.COMMANDS["libpng"])

    def test_build_pngtest_links_the_built_libpng_and_zlib(self):
        # pngtest must be compiled from the package's own source against the
        # built libpng16.a and zlib archive; no host libpng may leak in.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "libpng/src/pngtest.c"
            source.parent.mkdir(parents=True)
            source.write_text("int main(void) { return 0; }\n")
            (root / "libpng/src/pngtest.png").write_bytes(b"\x89PNG")
            (root / "libpng/dest/usr/include").mkdir(parents=True)
            (root / "libpng/dest/usr/lib").mkdir(parents=True)
            (root / "libpng/dest/usr/lib/libpng16.a").write_bytes(b"a")
            (root / "zlib/dest/usr/include").mkdir(parents=True)
            (root / "zlib/dest/usr/lib").mkdir(parents=True)
            (root / "zlib/dest/usr/lib/libz.a").write_bytes(b"a")
            out = root / "out"
            out.mkdir()
            called = {}

            def run(argv, **kwargs):
                called["argv"] = argv
                Path(argv[argv.index("-o") + 1]).write_bytes(b"\x7fELF")
                return mock.Mock(returncode=0, stdout="", stderr="")

            with (
                mock.patch.object(dg, "OUT_ROOT", root),
                mock.patch.object(dg.subprocess, "run", side_effect=run),
            ):
                binary, image = dg.build_pngtest(out)
        argv = called["argv"]
        self.assertIn(str(source), argv)
        self.assertIn(str(root / "libpng/dest/usr/lib/libpng16.a"), argv)
        self.assertIn(str(root / "zlib/dest/usr/lib/libz.a"), argv)
        self.assertEqual(binary, out / "pngtest")
        self.assertEqual(image, root / "libpng/src/pngtest.png")
        self.assertNotIn("-lpng16", argv)

    def test_build_pngtest_reports_a_missing_package_tree(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out = root / "out"
            out.mkdir()
            with mock.patch.object(dg, "OUT_ROOT", root):
                with self.assertRaises(dg.GuestFailure) as caught:
                    dg.build_pngtest(out)
        self.assertIn("pngtest.c", str(caught.exception))


class LibjpegTurboCommandTest(unittest.TestCase):
    def test_libjpeg_turbo_runs_a_real_transform(self):
        # Row 115 accepts a real codec operation, not the cjpeg usage banner:
        # cjpeg compresses the known PPM, jpegtran re-encodes the JPEG without
        # changing a coefficient, and both JPEGs are decoded with djpeg.
        command = dg.COMMANDS["libjpeg-turbo"]
        self.assertNotIn("--help", command)
        self.assertIn("-outfile", command)
        self.assertIn(dg.LIBJPEG_PPM, command)
        self.assertIn(dg.LIBJPEG_JPEG, command)
        self.assertIn(dg.LIBJPEG_TRANSFORMED, command)
        self.assertIn(dg.LIBJPEG_DECODED, command)
        self.assertIn(dg.LIBJPEG_TRANSFORMED_DECODED, command)
        self.assertIn(dg.LIBJPEG_COMPARE, command)
        self.assertLess(command.index("rm -f"), command.index("{bin}"))
        self.assertLess(command.index("{bin}"), command.index("jpegtran"))
        self.assertLess(command.index("jpegtran"), command.index("djpeg"))
        self.assertLess(command.index("djpeg"), command.index(dg.LIBJPEG_COMPARE))
        self.assertEqual(command.count("&&"), 4)

    def test_libjpeg_turbo_fixture_is_a_known_ppm(self):
        fixture = ROOT / dg.LIBJPEG_FIXTURE
        self.assertTrue(fixture.is_file())
        header = fixture.read_text(encoding="ascii").splitlines()
        self.assertEqual(header[0], "P3")
        width, height = (int(value) for value in header[1].split())
        self.assertGreater(width, 0)
        self.assertGreater(height, 0)
        self.assertEqual(header[2], "255")

    def test_libjpeg_turbo_fixture_is_staged_next_to_the_binary(self):
        fixture, guest_path = dg.ROW_CONFIGS["libjpeg-turbo"]
        self.assertEqual(fixture, dg.LIBJPEG_FIXTURE)
        self.assertEqual(guest_path, dg.LIBJPEG_PPM)

    def test_libjpeg_turbo_row_prefers_cjpeg_and_stages_both_decoders(self):
        # The package installs cjpeg, djpeg, jpegtran, rdjpgcom, tjbench and
        # wrjpgcom; the row needs cjpeg as the primary and both djpeg and
        # jpegtran as the extra tools.
        self.assertEqual(dg.BIN_PREF["libjpeg-turbo"], "cjpeg")
        self.assertEqual(
            dg.ROW_TOOLS["libjpeg-turbo"], ("djpeg", "jpegtran")
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bindir = root / "libjpeg-turbo/dest/usr/bin"
            bindir.mkdir(parents=True)
            for tool in ("cjpeg", "djpeg", "jpegtran", "rdjpgcom", "tjbench"):
                (bindir / tool).write_bytes(b"\x7fELF")
            with mock.patch.object(dg, "OUT_ROOT", root):
                self.assertEqual(dg.find_binary("libjpeg-turbo"), bindir / "cjpeg")
                self.assertEqual(
                    dg.find_installed("libjpeg-turbo", "djpeg"),
                    bindir / "djpeg",
                )
                self.assertEqual(
                    dg.find_installed("libjpeg-turbo", "jpegtran"),
                    bindir / "jpegtran",
                )

    def test_build_ppm_compare_compiles_the_lane_source(self):
        # The PPM comparator is a lane helper linked against the base libc
        # only; it must not be a host binary and must not pull in libjpeg.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out = root / "out"
            out.mkdir()
            called = {}

            def run(argv, **kwargs):
                called["argv"] = argv
                Path(argv[argv.index("-o") + 1]).write_bytes(b"\x7fELF")
                return mock.Mock(returncode=0, stdout="", stderr="")

            with (
                mock.patch.object(dg, "OUT_ROOT", root),
                mock.patch.object(dg.subprocess, "run", side_effect=run),
            ):
                binary = dg.build_ppm_compare(out)
        argv = called["argv"]
        self.assertIn(str(ROOT / dg.LIBJPEG_COMPARE_SOURCE), argv)
        self.assertNotIn("-ljpeg", argv)
        self.assertNotIn("-lturbojpeg", argv)
        self.assertEqual(binary, out / "k600-ppmcmp")

    def test_build_ppm_compare_reports_a_missing_source(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out = root / "out"
            out.mkdir()
            with mock.patch.object(dg, "OUT_ROOT", root):
                with mock.patch.object(
                    dg,
                    "LIBJPEG_COMPARE_SOURCE",
                    "tests/libc/package-lanes/steve/libjpeg-turbo/missing.c",
                ):
                    with self.assertRaises(dg.GuestFailure) as caught:
                        dg.build_ppm_compare(out)
        self.assertIn("missing.c", str(caught.exception))


class MatrixRecordTest(unittest.TestCase):
    def test_counts_and_sorted_rows(self):
        args = type("Args", (), {"accel": "kvm", "smp": 2})()
        rows = [
            {"name": "z", "status": "pass"},
            {"name": "a", "status": "fail"},
            {"name": "m", "status": "deferred-artifact"},
            {"name": "g", "status": "gate-fail"},
        ]
        record = dg.matrix_record("candidate", args, rows, 3)
        self.assertEqual([row["name"] for row in record["rows"]], ["a", "g", "m", "z"])
        self.assertEqual(record["built"], 1)
        self.assertEqual(record["failed"], 1)
        self.assertEqual(record["deferred_artifact"], 1)
        self.assertEqual(record["gate_fail"], 1)
        self.assertEqual(record["groups"], 3)

    def test_write_matrix_round_trips(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            dg.write_matrix(out, {"ticket": "K600-122", "rows": []})
            loaded = __import__("json").loads((out / "guest-matrix.json").read_text())
            self.assertEqual(loaded["ticket"], "K600-122")


if __name__ == "__main__":
    unittest.main()
