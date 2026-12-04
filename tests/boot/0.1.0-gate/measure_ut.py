#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

"""Unit tests for the S85i 0.1.0 boot-time and login gate measurement core.

Run: python3 tests/boot/0.1.0-gate/measure_ut.py

These tests pin the budget boundaries, the host-clock statistics, the kernel
build-id parse and the serial login state machine before any QEMU cell runs.
They never boot a guest.
"""

import unittest

import measure


class StatisticsTests(unittest.TestCase):
    def test_odd_count_min_median_max(self):
        self.assertEqual(measure.statistics([900, 700, 800]), (700, 800, 900))

    def test_even_count_median_is_the_mean_of_the_middle_pair(self):
        self.assertEqual(
            measure.statistics([1200, 800, 1000, 900]),
            (800, 950, 1200),
        )

    def test_empty_series_is_rejected(self):
        with self.assertRaises(ValueError):
            measure.statistics([])


class BudgetTests(unittest.TestCase):
    def test_under_every_budget_passes(self):
        self.assertEqual(measure.budget_failures(900, 1200, 300, 1000), [])

    def test_boot_at_five_seconds_fails(self):
        failures = measure.budget_failures(5000, 1200, 300, 1000)
        self.assertEqual(len(failures), 1)
        self.assertIn("boot", failures[0])

    def test_complete_login_at_five_seconds_fails(self):
        failures = measure.budget_failures(900, 5000, 300, 1000)
        self.assertEqual(len(failures), 1)
        self.assertIn("complete", failures[0])

    def test_kernel_startup_at_one_second_fails(self):
        failures = measure.budget_failures(900, 1200, 1000, 1000)
        self.assertEqual(len(failures), 1)
        self.assertIn("kernel startup", failures[0])

    def test_zero_kernel_budget_reports_only(self):
        self.assertEqual(measure.budget_failures(900, 1200, 9999, 0), [])


class KernelIdentityTests(unittest.TestCase):
    def test_build_id_is_parsed_from_the_banner(self):
        serial = (
            b"loader: RavenBSD loader 0.1 (x86_64)\r\n"
            b"RavenBSD kernel 0.1 (x86_64) 2a375db84 2026-12-02\r\n"
        )
        self.assertEqual(measure.kernel_build_id(serial), "2a375db84")

    def test_missing_banner_has_no_build_id(self):
        self.assertIsNone(measure.kernel_build_id(b"login: "))


class SerialArgvTests(unittest.TestCase):
    def test_only_the_serial_placeholder_is_replaced(self):
        argv = ["qemu-system-x86_64", "-serial", "@SERIAL@", "-m", "512M"]
        self.assertEqual(
            measure.serial_argv(argv, "/tmp/x.sock"),
            [
                "qemu-system-x86_64",
                "-serial",
                "unix:/tmp/x.sock,server=on,wait=off",
                "-m",
                "512M",
            ],
        )


class DialogueTests(unittest.TestCase):
    def test_login_password_and_prompt_in_one_chunk(self):
        dialogue = measure.Dialogue()
        actions = dialogue.feed(
            b"Welcome to RavenBSD\nlogin: Password: raven# "
        )
        self.assertEqual(actions, ["login", "password", "complete"])
        self.assertTrue(dialogue.complete)

    def test_prompt_before_login_is_ignored(self):
        dialogue = measure.Dialogue()
        self.assertEqual(dialogue.feed(b"raven# "), [])
        self.assertFalse(dialogue.complete)

    def test_password_is_not_sent_twice(self):
        dialogue = measure.Dialogue()
        self.assertEqual(dialogue.feed(b"login: "), ["login"])
        self.assertEqual(dialogue.feed(b"Password: "), ["password"])
        self.assertEqual(dialogue.feed(b"Password: raven# "), ["complete"])
        self.assertTrue(dialogue.complete)


class ForbiddenOutputTests(unittest.TestCase):
    def test_panic_is_rejected(self):
        self.assertIsNotNone(measure.forbidden_output(b"kernel panic: boom"))

    def test_normal_login_is_clean(self):
        self.assertIsNone(measure.forbidden_output(b"Welcome\nlogin: "))


if __name__ == "__main__":
    unittest.main(verbosity=2)
