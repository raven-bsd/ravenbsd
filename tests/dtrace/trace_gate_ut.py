#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Unit tests for the K600-124 release-image trace gate helpers.

Run with `python3 tests/dtrace/gate_ut.py`; no QEMU, guest or network access is
needed. The record and summary samples are the merged K660/K662 wire format.
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import trace_gate as gate  # noqa: E402

OPEN = 97
ENOENT = 2
TID = 47


def entry(tid: int = TID, syscall: int = OPEN) -> str:
    return (
        f"cpu=0 probe=1 tid={tid} syscall={syscall} ts=6591091745 "
        "args=0x7fffffffebe0,0x0,0x0,0x0"
    )


def ret(tid: int = TID, syscall: int = OPEN, value: int = -ENOENT) -> str:
    errno = -value
    return (
        f"cpu=0 probe=2 tid={tid} syscall={syscall} ret={value} "
        f"errno={errno} ts=6591092183"
    )


def summary(read: int = 7, shown: int = 7, dropped: int = 0) -> str:
    return f"dtrace: thread=all read={read} shown={shown} dropped={dropped}"


def capture(
    *,
    with_entry: bool = True,
    with_return: bool = True,
    dropped: int = 0,
    second_read: int = 0,
) -> str:
    records = []
    if with_entry:
        records.append(entry())
    if with_return:
        records.append(ret())
    records.append(entry(syscall=3))
    records.append(ret(syscall=3, value=24))
    lines = records + [
        summary(len(records), len(records), dropped),
        summary(second_read, second_read, dropped),
    ]
    return "\n".join(lines) + "\n"


class SyscallTableTests(unittest.TestCase):
    def test_the_contract_table_names_the_open_syscall(self):
        table = gate.syscall_table()
        self.assertEqual(table[0x24], "thread_self")
        self.assertEqual(table[OPEN], "open")

    def test_the_contract_table_names_the_enoent_errno(self):
        errnos = gate.errno_table()
        self.assertEqual(errnos["ENOENT"], ENOENT)


class ParseTests(unittest.TestCase):
    def test_entry_and_return_records_are_parsed(self):
        records = gate.parse_records(capture())
        self.assertEqual(len(records), 4)
        self.assertEqual(records[0]["probe"], 1)
        self.assertEqual(records[0]["syscall"], OPEN)
        self.assertEqual(records[1]["probe"], 2)
        self.assertEqual(records[1]["ret"], -ENOENT)
        self.assertEqual(records[1]["errno"], ENOENT)
        self.assertEqual(records[1]["tid"], TID)

    def test_summaries_are_parsed(self):
        summaries = gate.parse_summaries(capture(second_read=64))
        self.assertEqual(len(summaries), 2)
        self.assertEqual(summaries[0]["read"], 4)
        self.assertEqual(summaries[0]["shown"], 4)
        self.assertEqual(summaries[1]["read"], 64)

    def test_a_summary_line_is_not_a_record(self):
        self.assertEqual(gate.parse_records(summary()), [])

    def test_a_command_echo_is_ignored(self):
        self.assertEqual(gate.parse_records("raven# /bin/dtrace -r 4096\n"), [])


class AnalyzeTraceTests(unittest.TestCase):
    def test_the_failing_open_pair_is_accepted(self):
        analysis = gate.analyze_trace(capture(), OPEN, ENOENT, "open")
        self.assertEqual(analysis["records"], 4)
        self.assertEqual(analysis["failing_call"]["name"], "open")
        self.assertEqual(analysis["failing_call"]["syscall"], OPEN)
        self.assertEqual(analysis["failing_call"]["ret"], -ENOENT)
        self.assertEqual(analysis["failing_call"]["errno"], ENOENT)
        self.assertEqual(analysis["failing_call"]["tid"], TID)
        self.assertEqual(analysis["second_summary"]["read"], 0)

    def test_a_missing_entry_record_is_rejected(self):
        with self.assertRaises(gate.GateFailure) as raised:
            gate.analyze_trace(
                capture(with_entry=False), OPEN, ENOENT, "open"
            )
        self.assertEqual(raised.exception.stage, gate.RECORDS)
        self.assertIn("no entry record", raised.exception.detail)

    def test_a_missing_return_record_is_rejected(self):
        with self.assertRaises(gate.GateFailure) as raised:
            gate.analyze_trace(
                capture(with_return=False), OPEN, ENOENT, "open"
            )
        self.assertEqual(raised.exception.stage, gate.RECORDS)
        self.assertIn("no return record", raised.exception.detail)

    def test_a_dropped_record_is_rejected(self):
        with self.assertRaises(gate.GateFailure) as raised:
            gate.analyze_trace(capture(dropped=3), OPEN, ENOENT, "open")
        self.assertEqual(raised.exception.stage, gate.RECORDS)
        self.assertIn("dropped 3 records", raised.exception.detail)

    def test_an_undrained_second_read_is_rejected(self):
        case = capture()
        case = case.replace(summary(0, 0), summary(5, 5))
        with self.assertRaises(gate.GateFailure) as raised:
            gate.analyze_trace(case, OPEN, ENOENT, "open")
        self.assertEqual(raised.exception.stage, gate.RECORDS)
        self.assertIn("second read is not empty", raised.exception.detail)

    def test_a_zero_record_trace_is_rejected(self):
        case = f"{summary(0, 0)}\n{summary(0, 0)}\n"
        with self.assertRaises(gate.GateFailure) as raised:
            gate.analyze_trace(case, OPEN, ENOENT, "open")
        self.assertEqual(raised.exception.stage, gate.RECORDS)
        self.assertIn("zero records", raised.exception.detail)

    def test_a_wrong_errno_is_rejected(self):
        case = capture().replace(
            f"ret={-ENOENT} errno={ENOENT}", "ret=-5 errno=5"
        )
        with self.assertRaises(gate.GateFailure) as raised:
            gate.analyze_trace(case, OPEN, ENOENT, "open")
        self.assertEqual(raised.exception.stage, gate.RECORDS)


class BudgetTests(unittest.TestCase):
    def test_a_kvm_boot_under_the_budget_passes(self):
        self.assertTrue(gate.budget_verdict(4999, "kvm"))

    def test_a_kvm_boot_at_the_budget_fails(self):
        with self.assertRaises(gate.GateFailure) as raised:
            gate.budget_verdict(5000, "kvm")
        self.assertEqual(raised.exception.stage, gate.BUDGET)

    def test_tcg_is_not_subject_to_the_budget(self):
        self.assertTrue(gate.budget_verdict(20000, "tcg"))
        self.assertTrue(gate.budget_verdict(None, "tcg"))

    def test_a_missing_kvm_measurement_fails(self):
        with self.assertRaises(gate.GateFailure):
            gate.budget_verdict(None, "kvm")

    def test_the_s786_manifest_measurement_is_read(self):
        self.assertEqual(gate.manifest_boot_ms({"boot_to_prompt_ms": 4100}), 4100)
        self.assertIsNone(gate.manifest_boot_ms({"boot_to_prompt_ms": None}))
        self.assertIsNone(gate.manifest_boot_ms({}))


if __name__ == "__main__":
    unittest.main(verbosity=2)
