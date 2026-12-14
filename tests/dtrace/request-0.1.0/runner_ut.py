# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Contract tests for the acceptance runner; no QEMU or build is mocked green."""
import pathlib
import os
import subprocess
import tempfile
import unittest
import struct
import uuid
from types import SimpleNamespace

import acceptance
import release_boot

TEST_TMP = os.environ.get("TMPDIR", "/tmp/opencode")


class RunnerTest(unittest.TestCase):
    def test_exact_required_cells(self):
        self.assertEqual(set(acceptance.CELLS), {
            "fs-x86_64-tcg1", "fs-x86_64-tcg4", "fs-x86_64-kvm4",
            "fs-aarch64-tcg4", "pager-x86_64-tcg4",
            "boot-x86_64-kvm4", "boot-aarch64-tcg4",
        })
        self.assertEqual(acceptance.EXTRA_CELLS, ("boot-x86_64-tcg4",))

    def test_prepared_images_require_a_pair_and_a_boot_cell(self):
        for args in [
            ["--cell", "boot-x86_64-kvm4", "--image", "/unused"],
            ["--cell", "boot-x86_64-kvm4", "--root-disk", "/unused"],
            ["--cell", "fs-x86_64-kvm4", "--image", "/unused", "--root-disk", "/unused-root"],
        ]:
            result = subprocess.run(
                ["sh", str(pathlib.Path(__file__).with_name("run.sh")),
                 "--out", "/unused", *args], capture_output=True, timeout=5,
            )
            self.assertEqual(result.returncode, 2)

    def test_prepared_inputs_are_pristine_independent_copies_with_hashes(self):
        import json
        with tempfile.TemporaryDirectory(dir=TEST_TMP) as directory:
            base = pathlib.Path(directory)
            image, disk, out = base / "esp.img", base / "root.img", base / "evidence"
            out.mkdir()
            image.write_bytes(b"actual ESP bytes")
            disk.write_bytes(b"actual pristine root bytes")
            esp_copy, root_copy = release_boot.prepare_inputs(out, "x86_64", image, disk)
            record = json.loads((out / "prepared-input.json").read_text())
            self.assertEqual(record["esp_sha256"], acceptance.sha(image))
            self.assertEqual(record["root_input_sha256"], acceptance.sha(disk))
            self.assertEqual(esp_copy.read_bytes(), image.read_bytes())
            self.assertEqual(root_copy.read_bytes(), disk.read_bytes())
            root_copy.write_bytes(b"guest write")
            self.assertEqual(disk.read_bytes(), b"actual pristine root bytes")

    def test_prepared_inputs_reject_missing_or_identical_disks(self):
        with tempfile.TemporaryDirectory(dir=TEST_TMP) as directory:
            base = pathlib.Path(directory)
            image = base / "esp.img"
            image.write_bytes(b"ESP")
            with self.assertRaisesRegex(ValueError, "requires"):
                release_boot.prepare_inputs(base, "x86_64", image)
            with self.assertRaisesRegex(ValueError, "missing"):
                release_boot.prepare_inputs(base, "x86_64", image, base / "missing.img")
            with self.assertRaisesRegex(ValueError, "distinct"):
                release_boot.prepare_inputs(base, "x86_64", image, image)

    def test_existing_directory_is_never_reused(self):
        with tempfile.TemporaryDirectory(dir=TEST_TMP) as directory:
            path = pathlib.Path(directory)
            sentinel = path / "result.json"
            sentinel.write_text("old evidence")
            with self.assertRaises(FileExistsError):
                acceptance.fresh_output(path)
            self.assertEqual(sentinel.read_text(), "old evidence")

    def test_shell_entry_rejects_bad_cell_without_running_a_build(self):
        result = subprocess.run(
            ["sh", str(pathlib.Path(__file__).with_name("run.sh")),
             "--cell", "not-a-cell", "--out", "/unused"],
            capture_output=True, timeout=5,
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn(b"invalid choice", result.stderr)

    def test_frames_cannot_be_substituted_by_a_success_marker(self):
        with self.assertRaisesRegex(ValueError, "BEGIN"):
            acceptance.events("dtrace-request-storage: ok\n")

    def test_malformed_frame_is_not_ignored(self):
        with self.assertRaisesRegex(ValueError, "checksum"):
            acceptance.events("DTR1 BEGIN 1 pid 1 0 1 2 00000000\n")

    def test_missing_service_or_concurrency_is_not_a_pass(self):
        with self.assertRaisesRegex(ValueError, "service"):
            acceptance.check_matrix("dtrace-request-storage: ok\n", [])

    def test_preinit_boot_predicate_rejects_late_arm(self):
        with self.assertRaisesRegex(ValueError, "before"):
            acceptance.check_early_boot(
                "process: starting /init\nsvcd: bootstrap plan: x\n"
                "DTR1 BEGIN 1 boot 0 0 1 2 deadbeef\n", [],
            )

    def test_preinit_boot_predicate_requires_storage_edges(self):
        with self.assertRaisesRegex(ValueError, "storage"):
            acceptance.check_early_boot(
                "DTR1 BEGIN 1 boot 0 0 1 2 deadbeef\n"
                "process: starting /init\nsvcd: bootstrap plan: x\n",
                [{"kind": 16}, {"kind": 17}],
            )

    def test_boot_budget_is_strict_and_architecture_specific(self):
        acceptance.check_login_budget("x86_64", 4999)
        acceptance.check_login_budget("aarch64", 9999)
        for arch, elapsed in [("x86_64", 5000), ("aarch64", 10000)]:
            with self.assertRaisesRegex(ValueError, "budget"):
                acceptance.check_login_budget(arch, elapsed)

    def test_dead_caller_cannot_return_but_live_downstream_worker_can(self):
        def record(kind, ident, **fields):
            return dict(
                {"kind": kind, "id": ident, "root": 1, "pid": 10, "peer_pid": 20,
                 "peer_role": 1, "op": 2, "peer_tid": 30, "parent_kind": 0, "parent": 0},
                **fields,
            )
        records = [
            record(3, 2),
            record(4, 2),
            record(5, 2, peer_tid=31),
            record(1, 3, pid=20, parent_kind=2, parent=2),
            record(3, 4, pid=20, peer_role=2, parent_kind=1, parent=3),
            record(4, 4),
            record(7, 2, status=5),
            record(2, 3, pid=20, op=107, parent_kind=2, parent=2),
        ]
        acceptance.storage_chain(records, "cancelled")
        records.append(record(2, 1, pid=10, op=107))
        with self.assertRaisesRegex(ValueError, "dead caller"):
            acceptance.storage_chain(records, "cancelled")

    def test_installed_config_changes_only_one_token(self):
        source = 'cmdline = "console=ttyS0"\nlog_level = "info"\n'
        armed = release_boot.boot_config(source, "dtrace=boot-fs,45")
        self.assertEqual(armed, source.replace('ttyS0"', 'ttyS0 dtrace=boot-fs,45"'))
        self.assertEqual(release_boot.boot_config(source, ""), source)
        with self.assertRaisesRegex(ValueError, "already"):
            release_boot.boot_config(armed, "dtrace=boot-fs,45")
        with self.assertRaisesRegex(ValueError, "exactly one"):
            release_boot.boot_config(source + source, "")

    def test_esp_offset_comes_from_gpt_not_a_fixed_lba(self):
        data = bytearray(4096)
        data[512:520] = b"EFI PART"
        struct.pack_into("<QII", data, 512 + 72, 2, 1, 128)
        data[1024:1040] = uuid.UUID("c12a7328-f81f-11d2-ba4b-00a0c93ec93b").bytes_le
        struct.pack_into("<Q", data, 1024 + 32, 4096)
        with tempfile.TemporaryDirectory(dir=TEST_TMP) as directory:
            image = pathlib.Path(directory) / "gpt.img"
            image.write_bytes(data)
            self.assertEqual(release_boot.esp_offset(image), 4096 * 512)

    def test_command_marker_does_not_replace_brush_readiness(self):
        serial = object.__new__(release_boot.Serial)
        serial.process = SimpleNamespace(poll=lambda: None)
        serial._drain = lambda: None
        serial.raw = bytearray(b"MARKER\n")
        with self.assertRaisesRegex(ValueError, "timeout"):
            serial.since(0, "^MARKER$", 0.001, prompt=True)
        serial.raw.extend(b"raven# ")
        self.assertIn("MARKER", serial.since(0, "^MARKER$", 0.1, prompt=True))

    def test_live_read_is_prepared_before_capture_without_disabling_shell_policy(self):
        calls = []
        serial = SimpleNamespace(issue=lambda line, pattern: calls.append((line, pattern)))
        command = release_boot.prepare_live_read(serial)
        self.assertEqual(command, "dr")
        self.assertEqual(calls, [
            ("dr() { /bin/cat /etc/mounts && echo DTRACE-RELEASE-CAT-OK; }; echo DTRACE-READ-READY",
             r"^DTRACE-READ-READY$"),
        ])

    def test_export_waits_for_fragmented_footer_through_newline(self):
        serial = object.__new__(release_boot.Serial)
        serial.process = SimpleNamespace(poll=lambda: None)
        serial.raw = bytearray(b"old output\n")
        start = len(serial.raw)
        footer = b"DTR1 END 1 4245743135 deadbeef\r\n"
        remaining = list(footer)

        def drain():
            self.assertTrue(remaining, "controller read beyond the complete footer")
            serial.raw.append(remaining.pop(0))

        serial._drain = drain
        fresh = serial.export(start, 1)
        self.assertEqual(remaining, [], "partial footer satisfied export readiness")
        self.assertTrue(fresh.endswith("\n"))

    def test_export_does_not_accept_unterminated_footer(self):
        serial = object.__new__(release_boot.Serial)
        serial.process = SimpleNamespace(poll=lambda: None)
        serial.raw = bytearray(b"DTR1 END 1 4245743135 deadbeef")
        serial._drain = lambda: None
        with self.assertRaisesRegex(ValueError, "timeout"):
            serial.export(0, 0.001)

    def test_release_export_requires_complete_transport_not_zero_ring_loss(self):
        clean = ("capture=1 health=clean cut_ns=10 full=0 unsupported=0 copy=0 "
                 "coverage=0 discard=0\n"
                 "transcript_missing=Some(0) malformed=0 clipped=0\n")
        lossy = clean.replace("health=clean", "health=lossy").replace("full=0", "full=7")
        release_boot.check_report(0, clean)
        release_boot.check_report(3, lossy)
        for code, text in [
            (3, lossy.replace("health=lossy", "health=incomplete")),
            (3, lossy.replace("Some(0)", "Some(1)")),
            (3, lossy.replace("malformed=0", "malformed=1")),
            (3, lossy.replace("clipped=0", "clipped=1")),
            (3, lossy.replace("full=7", "full=0")),
            (0, lossy), (3, clean), (1, clean), (0, "no DTrace capture\n"),
        ]:
            with self.subTest(code=code, text=text):
                with self.assertRaises(ValueError):
                    release_boot.check_report(code, text)


if __name__ == "__main__":
    unittest.main()
