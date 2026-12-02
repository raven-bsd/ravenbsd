#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Unit tests for the K600-151 real-bug trace gate (no QEMU)."""

import unittest

import real_bugs_gate as gate


def line(pid, ppid, tid, name, args, ret, errno=0, detail=None):
    text = f"[pid={pid} ppid={ppid} tid={tid}] {name}({args}) = {ret}"
    if errno:
        text += f" errno={errno} ({detail or 'error'})"
    return text


PERL_TRACE = "\n".join(
    [
        line(1, 0, 1, "proc_fork", "0x0, 0x0, 0x0, 0x0", 41),
        line(41, 1, 7, "execve", '"/opt/k600/perl/perl"', 0),
        line(41, 1, 7, "open", '"file:/usr/lib/perl5/5.40.1/strict.pm", 0x1, 0x0', -2, 2, "no such file or directory"),
        line(41, 1, 7, "fstat", "0x3, 0x5000, 0x0", 0),
        line(41, 1, 7, "write", "0x2, 0x5001, 0x19", 25),
        line(41, 1, 7, "exit", "0xff, 0x0, 0x0, 0x0", 0),
        "dtrace: target pid=41 tid=7 read=6 shown=6 dropped=0",
    ]
)

ZSH_TRACE = "\n".join(
    [
        line(1, 0, 1, "proc_fork", "0x0, 0x0, 0x0, 0x0", 52),
        line(52, 1, 8, "execve", '"/opt/k600/zsh/zsh"', 0),
        line(52, 1, 8, "open", '"file:/opt/k600/zsh/functions/is-at-least", 0x1, 0x0', 5),
        line(52, 1, 8, "fstat", "0x5, 0x5000, 0x0", -9, 9, "bad file descriptor"),
        line(52, 1, 8, "exit", "0x1, 0x0, 0x0, 0x0", 0),
    ]
)

SSHD_TRACE = "\n".join(
    [
        line(27, 1, 3, "proc_fork", "0x0, 0x0, 0x0, 0x0", 234881040),
        line(27, 1, 3, "accept", "0x5, 0x5000, 0x5004", 8),
        line(42, 27, 4, "execve", '"/usr/libexec/sshd-session"', 0),
        line(42, 27, 4, "dup", "0x200000e, 0xff, 0xff, 0x1", -9, 9, "bad file descriptor"),
        line(42, 27, 4, "open", '"file:/proc/42/fd", 0x10, 0x41', -2, 2, "no such file or directory"),
    ]
)

GUEST = "\n".join(
    [
        "K600-151-EXIT=255",
        "K600-151-STDOUT-END",
        "panic: frexp: *float* at -e line 1.",
        "K600-151-STDERR-END",
        PERL_TRACE,
        "K600-151-DONE",
    ]
)


class ParseTests(unittest.TestCase):
    def test_target_pids_are_in_exec_order(self):
        calls = gate.records(PERL_TRACE)
        self.assertEqual(gate.target_pids(calls, "/opt/k600/perl/perl"), [41])

    def test_missing_exec_is_an_error(self):
        calls = gate.records(PERL_TRACE)
        with self.assertRaises(gate.GateFailure) as raised:
            gate.target_pids(calls, "/opt/k600/zsh/zsh")
        self.assertEqual(raised.exception.stage, gate.TARGET)

    def test_pid_calls_select_one_process(self):
        calls = gate.records(SSHD_TRACE)
        self.assertEqual([call["pid"] for call in gate.pid_calls(calls, 42)], [42, 42, 42])
        self.assertEqual(
            [call["name"] for call in gate.pid_calls(calls, 42)],
            ["execve", "dup", "open"],
        )

    def test_first_failure_returns_the_first_errno_call(self):
        calls = gate.records(PERL_TRACE)
        failure = gate.first_failure(gate.pid_calls(calls, 41))
        self.assertIsNotNone(failure)
        self.assertEqual(failure["name"], "open")
        self.assertEqual(failure["errno"], 2)

    def test_first_failure_is_none_without_errno(self):
        calls = gate.records(SSHD_TRACE)
        self.assertIsNone(gate.first_failure(gate.pid_calls(calls, 27)))

    def test_path_calls_find_the_open_for_a_fixture(self):
        calls = gate.records(ZSH_TRACE)
        found = gate.path_calls(gate.pid_calls(calls, 52), "/opt/k600/zsh/functions/is-at-least")
        self.assertEqual(len(found), 1)
        self.assertEqual(found[0]["ret"], 5)

    def test_marker_value_is_parsed(self):
        self.assertEqual(gate.marker_value(GUEST, "K600-151-EXIT"), 255)
        self.assertIsNone(gate.marker_value(GUEST, "K600-151-MISSING"))

    def test_between_splits_guest_streams(self):
        self.assertEqual(
            gate.between(GUEST, "K600-151-EXIT=\\d+\\n", "K600-151-STDOUT-END"), ""
        )
        self.assertEqual(
            gate.between(GUEST, "K600-151-STDOUT-END\\n", "K600-151-STDERR-END"),
            "panic: frexp: *float* at -e line 1.\n",
        )
        self.assertIn(
            "execve", gate.between(GUEST, "K600-151-STDERR-END\\n", "K600-151-DONE")
        )


class JudgeTests(unittest.TestCase):
    def perl_spec(self):
        return gate.PACKAGE_CASES["perl"]

    def test_perl_panic_is_judged_green(self):
        calls = gate.records(GUEST)
        verdict = gate.judge_package(
            self.perl_spec(), calls, "", "panic: frexp: *float* at -e line 1.", 255
        )
        self.assertEqual(verdict["pid"], 41)
        self.assertEqual(verdict["failing"]["name"], "open")
        self.assertTrue(verdict["exit_reproduced"])

    def test_wrong_exit_is_rejected(self):
        calls = gate.records(GUEST)
        with self.assertRaises(gate.GateFailure) as raised:
            gate.judge_package(
                self.perl_spec(), calls, "", "panic: frexp: *float* at -e line 1.", 0
            )
        self.assertEqual(raised.exception.stage, gate.TARGET)
        self.assertIn("exit", raised.exception.detail)

    def test_missing_symptom_is_rejected(self):
        calls = gate.records(GUEST)
        with self.assertRaises(gate.GateFailure):
            gate.judge_package(self.perl_spec(), calls, "", "no panic here", 255)

    def test_missing_target_record_is_rejected(self):
        with self.assertRaises(gate.GateFailure) as raised:
            gate.judge_package(
                self.perl_spec(), [], "", "panic: frexp: *float*", 255
            )
        self.assertEqual(raised.exception.stage, gate.TARGET)

    def test_sshd_shape_requires_child_rexec_and_client(self):
        calls = gate.records(SSHD_TRACE)
        verdict = gate.judge_sshd(calls, 27, 0)
        self.assertEqual(verdict["listener_pid"], 27)
        self.assertEqual(verdict["child_pid"], 42)
        self.assertEqual(verdict["rexec"], "/usr/libexec/sshd-session")
        self.assertEqual(verdict["failing"]["name"], "dup")
        self.assertEqual(verdict["failing"]["errno"], 9)

    def test_sshd_failed_client_is_rejected(self):
        calls = gate.records(SSHD_TRACE)
        with self.assertRaises(gate.GateFailure) as raised:
            gate.judge_sshd(calls, 27, 255)
        self.assertEqual(raised.exception.stage, gate.TARGET)

    def test_sshd_without_child_is_rejected(self):
        calls = gate.records("\n".join(SSHD_TRACE.splitlines()[:2]))
        with self.assertRaises(gate.GateFailure):
            gate.judge_sshd(calls, 27, 0)


if __name__ == "__main__":
    unittest.main(verbosity=2)
