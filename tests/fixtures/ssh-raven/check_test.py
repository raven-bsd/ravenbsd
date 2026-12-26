#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

"""Unit checks for the K704 SSH remote-command gate classifier.

The failure modes are the contract: a 126 from the pre-fix `/usr/bin/rsh` account
shell, a missing remote status, an initfs spawn error and a PTY row without the
account home must never be reported as a pass.
"""

from __future__ import annotations

import unittest

import check

LISTING = "\n".join(check.ROOT_ENTRIES) + "\n"
STATUS_OK = "debug1: Exit status 0\n"


class CommandRowTest(unittest.TestCase):
    def test_raven_listing_with_status_zero_passes(self) -> None:
        self.assertTrue(check.command_row_ok(rc=0, stdout=LISTING, stderr=STATUS_OK))

    def test_exit_126_is_not_a_pass(self) -> None:
        stderr = "rsh: /usr/bin/ls: initfs is not mapped\n" + "debug1: Exit status 126\n"
        self.assertFalse(check.command_row_ok(rc=126, stdout="", stderr=stderr))

    def test_missing_remote_status_is_not_a_pass(self) -> None:
        self.assertFalse(check.command_row_ok(rc=0, stdout=LISTING, stderr=""))

    def test_masked_remote_status_is_not_a_pass(self) -> None:
        stderr = "debug1: Exit status 126\n"
        self.assertFalse(check.command_row_ok(rc=0, stdout=LISTING, stderr=stderr))

    def test_initfs_spawn_error_is_not_a_pass(self) -> None:
        stderr = "rsh: /usr/bin/ls: initfs is not mapped\n" + STATUS_OK
        self.assertFalse(check.command_row_ok(rc=0, stdout=LISTING, stderr=stderr))

    def test_initfs_listing_is_not_a_ufs_listing(self) -> None:
        self.assertFalse(check.command_row_ok(rc=0, stdout="bin/\ninit\n", stderr=STATUS_OK))


class PtyRowTest(unittest.TestCase):
    def test_home_directory_and_clean_close_pass(self) -> None:
        self.assertTrue(
            check.pty_row_ok(rc=0, stdout="/home/raven\n", stderr=STATUS_OK)
        )

    def test_missing_home_directory_is_not_a_pass(self) -> None:
        self.assertFalse(check.pty_row_ok(rc=0, stdout="/\n", stderr=STATUS_OK))

    def test_missing_remote_status_is_not_a_pass(self) -> None:
        self.assertFalse(check.pty_row_ok(rc=0, stdout="/home/raven\n", stderr=""))

    def test_shell_error_in_the_output_is_not_a_pass(self) -> None:
        self.assertFalse(
            check.pty_row_ok(
                rc=0,
                stdout="/home/raven\n",
                stderr="rsh: /usr/bin/pwd: initfs is not mapped\n",
            )
        )


if __name__ == "__main__":
    unittest.main()
