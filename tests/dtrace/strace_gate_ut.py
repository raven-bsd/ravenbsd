#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Unit tests for the K600-150 strace gate parser (host, no QEMU)."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import strace_gate as gate  # noqa: E402


ENTRY = '[pid=41 tid=7] open("/k600-150-absent-open", 0x0, 0x0) = -2 errno=2 (no such file or directory)'
FORK = "[pid=40 tid=3] proc_fork(0x0, 0x0, 0x0, 0x0) = 41"
EXEC = '[pid=41 tid=7] execve("/bin/sshd", 0x0, 0x0, 0x0) = -8 errno=8 (exec format error)'
SUMMARY = "dtrace: target pid=40 tid=0 read=11 shown=11 dropped=0"


class ParseTests(unittest.TestCase):
    def test_a_strace_line_keeps_the_pid_and_errno(self) -> None:
        calls = gate.parse_calls(ENTRY)
        self.assertEqual(len(calls), 1)
        call = calls[0]
        self.assertEqual(call["pid"], 41)
        self.assertEqual(call["tid"], 7)
        self.assertEqual(call["name"], "open")
        self.assertEqual(call["ret"], -2)
        self.assertEqual(call["errno"], 2)
        self.assertIn("/k600-150-absent-open", call["args"])

    def test_a_successful_line_has_no_errno(self) -> None:
        calls = gate.parse_calls('[pid=1 tid=2] open("/etc/motd", 0x0, 0x0) = 5')
        self.assertEqual(calls[0]["ret"], 5)
        self.assertEqual(calls[0]["errno"], 0)

    def test_a_summary_line_is_parsed(self) -> None:
        summaries = gate.parse_summaries(SUMMARY)
        self.assertEqual(summaries[0]["pid"], 40)
        self.assertEqual(summaries[0]["shown"], 11)
        self.assertEqual(summaries[0]["dropped"], 0)

    def test_plain_console_noise_is_ignored(self) -> None:
        self.assertEqual(gate.parse_calls("hello\nsvcd: up"), [])


class FilterTests(unittest.TestCase):
    def test_only_pid_keeps_the_listener(self) -> None:
        calls = gate.parse_calls(FORK)
        kept = gate.only_pid(calls, 40)
        self.assertEqual(len(kept), 1)
        self.assertEqual(kept[0]["name"], "proc_fork")

    def test_a_foreign_record_fails_the_listener_stage(self) -> None:
        with self.assertRaises(gate.GateFailure) as caught:
            gate.only_pid(gate.parse_calls("\n".join([FORK, ENTRY])), 40)
        self.assertEqual(caught.exception.stage, "listener")

    def test_the_fork_return_is_the_child_pid(self) -> None:
        self.assertEqual(gate.child_pid_from_fork(gate.parse_calls(FORK)), 41)

    def test_a_trace_without_a_fork_is_rejected(self) -> None:
        with self.assertRaises(gate.GateFailure):
            gate.child_pid_from_fork(gate.parse_calls(ENTRY))

    def test_the_last_fork_wins(self) -> None:
        calls = gate.parse_calls(
            "\n".join([FORK, "[pid=40 tid=3] proc_fork(0x0, 0x0, 0x0, 0x0) = 55"])
        )
        self.assertEqual(gate.last_fork_child(calls, 40), 55)

    def test_a_wildcard_trace_needs_the_listener_fork(self) -> None:
        with self.assertRaises(gate.GateFailure):
            gate.last_fork_child(gate.parse_calls(ENTRY), 40)


class VerdictTests(unittest.TestCase):
    def test_the_child_failure_is_the_first_nonzero_errno(self) -> None:
        calls = gate.parse_calls("\n".join([EXEC, ENTRY]))
        failure = gate.child_failure(calls, 41)
        self.assertIsNotNone(failure)
        self.assertEqual(failure["errno"], 8)

    def test_a_child_without_a_failure_is_none(self) -> None:
        self.assertIsNone(gate.child_failure(gate.parse_calls(FORK), 41))

    def test_the_fixture_open_is_found_by_path(self) -> None:
        call = gate.fixture_open(gate.parse_calls(ENTRY), gate.ABSENT_PATH)
        self.assertEqual(call["ret"], -2)

    def test_a_missing_fixture_open_is_rejected(self) -> None:
        with self.assertRaises(gate.GateFailure):
            gate.fixture_open(gate.parse_calls(FORK), gate.ABSENT_PATH)

    def test_analyze_requires_four_summaries(self) -> None:
        with self.assertRaises(gate.GateFailure):
            gate.analyze(SUMMARY)

    def test_analyze_rejects_a_dropped_record(self) -> None:
        text = "\n".join(
            [
                "dtrace: target pid=0 tid=0 read=1 shown=1 dropped=9",
                SUMMARY,
                SUMMARY,
                SUMMARY,
                ENTRY,
            ]
        )
        with self.assertRaises(gate.GateFailure):
            gate.analyze(text)

    def test_analyze_accepts_a_clean_capture(self) -> None:
        text = "\n".join([SUMMARY, SUMMARY, SUMMARY, SUMMARY, ENTRY])
        result = gate.analyze(text)
        self.assertEqual(result["summaries"][0]["shown"], 11)
        self.assertEqual(result["calls"][0]["name"], "open")


if __name__ == "__main__":
    unittest.main()
