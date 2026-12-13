#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Unit checks for the 0.1.0 UFS gate driver (no QEMU)."""

import re
import unittest

import gate


class StripAnsiTest(unittest.TestCase):
    def test_prompt_colour_is_removed(self):
        self.assertEqual(
            gate.strip_ansi(b"\x1b[38;5;183mraven# \x1b[0m\r\n"),
            "raven# \n",
        )

    def test_boot_screen_codes_are_removed(self):
        text = b"\x1b[2J\x1b[01;01H\x1b[1;36mR A V E N   B S D\x1b[0m\n"
        self.assertEqual(gate.strip_ansi(text), "R A V E N   B S D\n")


class ViolationTest(unittest.TestCase):
    def test_panic_line_is_a_violation(self):
        text = (
            "raven# \n"
            "thread 'main' (1) panicked at library/std/src/thread/local.rs:428:25:\n"
            "cannot access a Thread Local Storage value during or after destruction\n"
        )
        self.assertIn("panicked", gate.violation(text))

    def test_missing_ufs_root_is_a_violation(self):
        line = "svcd: root pivot: /: no UFS root device (no such file or directory)"
        self.assertEqual(gate.violation(line), line)

    def test_benign_boot_lines_are_clean(self):
        text = "000.00  resolvd             warn\nsvcd: root pivoted to UFS at /\n"
        self.assertIsNone(gate.violation(text))

    def test_process_fault_is_a_violation(self):
        line = (
            "process: fault-regs pid=23 rip=0x0 rsp=0x7fffffffdb20 rax=0x6 "
            "rbx=0x401000 rcx=0x0"
        )
        self.assertIn("fault-regs", gate.violation(line))

    def test_killed_by_page_fault_is_a_violation(self):
        line = "process: child command=child pid=23 ppid=1 killed by page fault at 0x0"
        self.assertIn("killed by page fault", gate.violation(line))


class SmpArgsTest(unittest.TestCase):
    def test_two_vcpus(self):
        self.assertEqual(gate.smp_args(2), ["-smp", "2"])

    def test_four_vcpus(self):
        self.assertEqual(gate.smp_args(4), ["-smp", "4"])

    def test_zero_is_rejected(self):
        with self.assertRaises(ValueError):
            gate.smp_args(0)

    def test_negative_is_rejected(self):
        with self.assertRaises(ValueError):
            gate.smp_args(-2)

    def test_non_integer_is_rejected(self):
        with self.assertRaises(ValueError):
            gate.smp_args("4")


class SshAttemptTimeoutTest(unittest.TestCase):
    def test_kvm_window(self):
        self.assertEqual(gate.ssh_attempt_timeout("kvm"), 15)

    def test_tcg_window_is_the_long_one(self):
        self.assertEqual(gate.ssh_attempt_timeout("tcg"), 180)
        self.assertGreater(
            gate.ssh_attempt_timeout("tcg"), gate.ssh_attempt_timeout("kvm")
        )

    def test_unknown_accelerator_is_rejected(self):
        with self.assertRaises(ValueError):
            gate.ssh_attempt_timeout("hvf")


class QemuArgsTest(unittest.TestCase):
    def args(self, accel, smp=4, mutation="none", host_port=None):
        return gate.qemu_args(
            "x86_64",
            accel,
            smp,
            "/tmp/esp.img",
            "/tmp/root.img",
            "/tmp/vars.fd",
            "/tmp/code.fd",
            mutation,
            host_port,
        )

    def test_kvm_cell_carries_two_vcpus(self):
        argv = self.args("kvm", smp=2)
        self.assertEqual(argv[argv.index("-smp") + 1], "2")
        self.assertIn("-enable-kvm", argv)
        self.assertIn("host", argv)
        self.assertIn("if=none,id=ufs,format=raw,file=/tmp/root.img", argv)
        self.assertIn("format=raw,file=/tmp/esp.img", argv)

    def test_kvm_cell_carries_four_vcpus(self):
        argv = self.args("kvm", smp=4)
        self.assertEqual(argv[argv.index("-smp") + 1], "4")

    def test_tcg_cell_carries_four_vcpus(self):
        argv = self.args("tcg", smp=4)
        self.assertEqual(argv[argv.index("-smp") + 1], "4")
        self.assertNotIn("-enable-kvm", argv)
        self.assertEqual(argv[argv.index("-cpu") + 1].split(",")[0], "Nehalem")

    def test_tcg_cell_has_qualified_bootstrap_entropy(self):
        argv = self.args("tcg", smp=4)
        cpu = argv[argv.index("-cpu") + 1]
        self.assertIn("+rdrand", cpu.split(","))

    def test_host_forward_is_user_network_only(self):
        argv = self.args("kvm", smp=2, host_port=12345)
        self.assertIn("user,id=n0,hostfwd=tcp:127.0.0.1:12345-:22", argv)
        self.assertNotIn("tap", " ".join(argv))

    def test_root_readonly_mutation(self):
        argv = self.args("kvm", mutation="root-readonly")
        self.assertIn("if=none,id=ufs,format=raw,readonly=on,file=/tmp/root.img", argv)

    def test_unknown_accelerator_is_rejected(self):
        with self.assertRaises(ValueError):
            self.args("xen")

    def test_unknown_arch_is_rejected(self):
        with self.assertRaises(ValueError):
            gate.qemu_args("riscv64", "tcg", 4, "e", "d", "v", "c", "none", None)

    def test_aarch64_uses_qualified_entropy_and_actual_ssh_forward(self):
        argv = gate.qemu_args("aarch64", "tcg", 4, "e", "d", "v", "c", "none", 12345)
        self.assertEqual(argv[0], "qemu-system-aarch64")
        self.assertIn("cortex-a72", argv)
        self.assertIn("virtio-rng-device", argv)
        self.assertIn("user,id=n0,hostfwd=tcp:127.0.0.1:12345-:22", argv)
        self.assertIn("virtio-blk-pci,drive=ufs,disable-legacy=on", argv)

    def test_unknown_mutation_is_rejected(self):
        with self.assertRaises(ValueError):
            self.args("kvm", mutation="no-login")


class SshVerdictTest(unittest.TestCase):
    marker = "S786-SSH-OK"

    def test_correct_password_and_wrong_password_refused(self):
        self.assertIsNone(
            gate.ssh_verdict(0, self.marker + "\n", 255, "Permission denied", self.marker)
        )

    def test_accepted_command_without_marker_fails(self):
        detail = gate.ssh_verdict(0, "login ok\n", 255, "Permission denied", self.marker)
        self.assertIn("marker", detail)

    def test_rejected_correct_password_fails(self):
        detail = gate.ssh_verdict(255, "", 255, "Permission denied", self.marker)
        self.assertIsNotNone(detail)

    def test_wrong_password_accepted_fails(self):
        detail = gate.ssh_verdict(0, self.marker, 0, self.marker, self.marker)
        self.assertIn("wrong password", detail)


class WaitSshBannerTest(unittest.TestCase):
    def test_ssh_banner_is_ready(self):
        import socket
        import threading

        server = socket.socket()
        server.bind(("127.0.0.1", 0))
        server.listen(1)
        port = server.getsockname()[1]

        def serve():
            connection, _ = server.accept()
            connection.sendall(b"SSH-2.0-test\r\n")
            connection.close()

        threading.Thread(target=serve, daemon=True).start()
        try:
            self.assertTrue(gate.wait_ssh_banner(port, 2))
        finally:
            server.close()

    def test_closed_port_is_not_ready(self):
        import socket

        probe = socket.socket()
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
        probe.close()
        self.assertFalse(gate.wait_ssh_banner(port, 0.2))


class BootBudgetTest(unittest.TestCase):
    def test_under_budget_passes(self):
        ok, worst, over = gate.boot_budget_verdict([4200, 4800], 5000)
        self.assertTrue(ok)
        self.assertEqual(worst, 4800)
        self.assertEqual(over, [])

    def test_exactly_the_budget_fails(self):
        ok, worst, over = gate.boot_budget_verdict([5000], 5000)
        self.assertFalse(ok)
        self.assertEqual(worst, 5000)
        self.assertEqual(over, [5000])

    def test_one_run_over_budget_fails_every_run(self):
        ok, _, over = gate.boot_budget_verdict([4100, 4999, 5200], 5000)
        self.assertFalse(ok)
        self.assertEqual(over, [5200])

    def test_no_runs_is_an_error(self):
        with self.assertRaises(ValueError):
            gate.boot_budget_verdict([], 5000)


class PromptTest(unittest.TestCase):
    def match(self, pattern, text):
        return re.search(pattern, text)

    def test_login_prompt_survives_a_trailing_service_line(self):
        self.assertIsNotNone(self.match(gate.LOGIN_PROMPT, "boot report\nlogin: svcd: resolvd up\n"))

    def test_login_prompt_at_end_of_stream(self):
        self.assertIsNotNone(self.match(gate.LOGIN_PROMPT, "boot report\nlogin: "))

    def test_password_prompt_at_end_of_stream(self):
        self.assertIsNotNone(self.match(gate.PASSWORD_PROMPT, "Password: "))

    def test_shell_prompt_with_ansi_stripped(self):
        self.assertIsNotNone(self.match(gate.SHELL_PROMPT, "raven# "))

    def test_sshd_up_survives_the_inline_login_prompt(self):
        self.assertIsNotNone(self.match(gate.SSHD_UP_PROMPT, "login: svcd: sshd up\n"))

    def test_sshd_up_at_line_start(self):
        self.assertIsNotNone(self.match(gate.SSHD_UP_PROMPT, "svcd: sshd up\n"))


class ImageMarkerTest(unittest.TestCase):
    def test_marker_present(self):
        import tempfile

        with tempfile.NamedTemporaryFile() as handle:
            handle.write(b"\0" * 4096 + b"S786-UFS-RW-OK" + b"\0" * 4096)
            handle.flush()
            self.assertTrue(gate.image_contains(handle.name, b"S786-UFS-RW-OK"))

    def test_marker_absent(self):
        import tempfile

        with tempfile.NamedTemporaryFile() as handle:
            handle.write(b"\0" * 4096)
            handle.flush()
            self.assertFalse(gate.image_contains(handle.name, b"S786-UFS-RW-OK"))

    def test_str_marker_is_encoded(self):
        import tempfile

        with tempfile.NamedTemporaryFile() as handle:
            handle.write(b"\0" * 4096 + b"S786-UFS-RW-OK" + b"\0" * 4096)
            handle.flush()
            self.assertTrue(gate.image_contains(handle.name, "S786-UFS-RW-OK"))


class ParseArgsTest(unittest.TestCase):
    base = [
        "--arch", "x86_64",
        "--accel", "kvm",
        "--smp", "2",
        "--esp", "/tmp/esp.img",
        "--disk", "/tmp/root.img",
        "--root", "/tmp/product",
        "--out", "/tmp/evidence",
    ]

    def test_defaults(self):
        args = gate.parse_args(self.base)
        self.assertEqual(args.mutation, "none")
        self.assertEqual(args.total_timeout, 300)
        self.assertEqual(args.budget_ms, 5000)
        self.assertEqual(gate.artifact_suffix(args), "x86_64-kvm-smp2")

    def test_mutation_suffix(self):
        args = gate.parse_args(self.base + ["--mutation", "root-readonly"])
        self.assertEqual(
            gate.artifact_suffix(args), "x86_64-kvm-smp2-root-readonly"
        )

    def test_smp_is_required(self):
        with self.assertRaises(SystemExit):
            gate.parse_args(
                ["--arch", "x86_64", "--accel", "kvm", "--esp", "e", "--disk", "d",
                 "--root", "r", "--out", "o"]
            )


if __name__ == "__main__":
    unittest.main(verbosity=2)
