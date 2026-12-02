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


ENTRY = (
    '[pid=41 ppid=1 tid=7] open("/k600-150-absent-open", 0x0, 0x0) = '
    "-2 errno=2 (no such file or directory)"
)
FORK = "[pid=40 ppid=1 tid=3] proc_fork(0x0, 0x0, 0x0, 0x0) = 335544336"
EXEC = (
    '[pid=41 ppid=40 tid=7] execve("/bin/sshd", 0x0, 0x0, 0x0) = '
    "-8 errno=8 (exec format error)"
)
CHILD_READ = "[pid=41 ppid=40 tid=7] read(0x8, 0x7fff, 0x100, 0x0) = 0"
SUMMARY = "dtrace: target pid=40 tid=0 read=11 shown=11 dropped=0"


class ParseTests(unittest.TestCase):
    def test_a_strace_line_keeps_the_pid_ppid_and_errno(self) -> None:
        calls = gate.parse_calls(ENTRY)
        self.assertEqual(len(calls), 1)
        call = calls[0]
        self.assertEqual(call["pid"], 41)
        self.assertEqual(call["ppid"], 1)
        self.assertEqual(call["tid"], 7)
        self.assertEqual(call["name"], "open")
        self.assertEqual(call["ret"], -2)
        self.assertEqual(call["errno"], 2)
        self.assertIn("/k600-150-absent-open", call["args"])

    def test_a_successful_line_has_no_errno(self) -> None:
        calls = gate.parse_calls(
            '[pid=1 ppid=0 tid=2] open("/etc/motd", 0x0, 0x0) = 5'
        )
        self.assertEqual(calls[0]["ret"], 5)
        self.assertEqual(calls[0]["errno"], 0)

    def test_a_summary_line_is_parsed(self) -> None:
        summaries = gate.parse_summaries(SUMMARY)
        self.assertEqual(summaries[0]["pid"], 40)
        self.assertEqual(summaries[0]["shown"], 11)
        self.assertEqual(summaries[0]["dropped"], 0)

    def test_plain_console_noise_is_ignored(self) -> None:
        self.assertEqual(gate.parse_calls("hello\nsvcd: up"), [])

    def test_stage_ids_are_parsed_from_the_ssh_channel(self) -> None:
        ids = gate.parse_ids(
            "K600-150-LISTENER=27\r\nK600-150-FIXTURE=61\r\nK600-150-WRONG=27\r\n"
        )
        self.assertEqual(ids, {"LISTENER": 27, "FIXTURE": 61, "WRONG": 27})

    def test_segments_split_calls_at_each_summary(self) -> None:
        text = "\n".join([FORK, SUMMARY, ENTRY, SUMMARY, CHILD_READ, SUMMARY])
        segments = gate.parse_segments(text)
        self.assertEqual(len(segments), 3)
        self.assertEqual(segments[0]["calls"][0]["name"], "proc_fork")
        self.assertEqual(segments[2]["calls"][0]["name"], "read")


class FilterTests(unittest.TestCase):
    def test_the_target_and_its_child_are_allowed(self) -> None:
        calls = gate.parse_calls("\n".join([FORK, ENTRY, CHILD_READ]))
        kept = gate.only_target(calls, 40)
        self.assertEqual({call["pid"] for call in kept}, {40, 41})

    def test_a_foreign_record_fails_the_listener_stage(self) -> None:
        calls = gate.parse_calls("\n".join([FORK, ENTRY, CHILD_READ]))
        with self.assertRaises(gate.GateFailure) as caught:
            gate.only_target(calls, 99)
        self.assertEqual(caught.exception.stage, "listener")

    def test_the_child_pid_comes_from_the_ppid(self) -> None:
        calls = gate.parse_calls("\n".join([FORK, EXEC, CHILD_READ]))
        self.assertEqual(gate.child_pid_from_records(calls, 40), 41)

    def test_a_trace_without_a_child_is_rejected(self) -> None:
        with self.assertRaises(gate.GateFailure):
            gate.child_pid_from_records(gate.parse_calls(FORK), 40)


class VerdictTests(unittest.TestCase):
    def test_the_child_failure_is_the_first_nonzero_errno(self) -> None:
        calls = gate.parse_calls("\n".join([CHILD_READ, EXEC, ENTRY]))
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

    def test_analyze_requires_three_summaries(self) -> None:
        with self.assertRaises(gate.GateFailure):
            gate.analyze(SUMMARY)

    def test_analyze_rejects_a_dropped_record(self) -> None:
        text = "\n".join(
            [
                "dtrace: target pid=0 tid=0 read=1 shown=1 dropped=9",
                SUMMARY,
                SUMMARY,
                ENTRY,
            ]
        )
        with self.assertRaises(gate.GateFailure):
            gate.analyze(text)

    def test_analyze_accepts_a_clean_capture(self) -> None:
        text = "\n".join([SUMMARY, SUMMARY, SUMMARY, ENTRY])
        result = gate.analyze(text)
        self.assertEqual(result["summaries"][0]["shown"], 11)
        self.assertEqual(result["calls"][0]["name"], "open")


if __name__ == "__main__":
    unittest.main()
