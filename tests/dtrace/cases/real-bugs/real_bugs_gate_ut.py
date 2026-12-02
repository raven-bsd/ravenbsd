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


PERL_FAILURE = "\n".join(
    [
        line(41, 18, 7, "nanosleep", "0x1, 0x5000, 0x0, 0x0", 0),
        line(41, 18, 7, "write", "0x2, 0x5001, 0x19", 25),
        line(41, 18, 7, "exit", "0xff, 0x0, 0x0, 0x0", 0),
        "dtrace: target pid=41 tid=0 read=3 shown=3 dropped=0",
    ]
)

ZSH_STARTUP = "\n".join(
    [
        line(52, 18, 8, "open", '"file:/opt/k600/zsh/zsh ", 0x18, 0x1', 67108880),
        line(52, 18, 8, "map", "0xf, 0xffffffff, 0x0, 0x2000", 35184372518912),
        line(52, 18, 8, "exit", "0x0, 0x0, 0x0, 0x0", 0),
    ]
)

ZSH_FAILURE = "\n".join(
    [
        line(52, 18, 8, "nanosleep", "0x1, 0x5000, 0x0, 0x0", 0),
        line(52, 18, 8, "open", '"file:/opt/k600/zsh/functions.zwc", 0x20, 0x1', -2, 2, "no such file or directory"),
        line(52, 18, 8, "open", '"file:/.zwc", 0xa, 0x1', -2, 2, "no such file or directory"),
        line(52, 18, 8, "write", "0x5, 0x5001, 0x24", 36),
        line(52, 18, 8, "exit", "0x1, 0x0, 0x0, 0x0", 0),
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

FOLLOW_TRACE = "\n".join(
    [
        line(20, 18, 57, "open", '"file:/opt/k600/netcat/nc", 0x18, 0x1', 67108877),
        line(20, 18, 57, "open", '"file:/libexec/ld-elf.so.1", 0x19, 0x1', 83886093),
        line(31, 20, 79, "open", '"file:/lib/libc.so.1", 0x13, 0x1', 6),
        line(31, 20, 79, "write", "0x5, 0x5000, 0x27", 39),
        line(32, 20, 80, "open", '"file:/tmp/k600-151.out", 0x16, 0x1', 7),
    ]
)

NETCAT_FAILURE = "\n".join(
    [
        line(31, 20, 79, "call", "0x3, 0x7fffffffe773, 0x45, 0x7fffffffe728", 69),
        line(31, 20, 79, "write", "0x5, 0x7fffffffd8d8, 0x27, 0xffffffff", 39),
    ]
)

GUEST = "\n".join(
    [
        "K600-151-EXIT=255",
        "K600-151-STDOUT-END",
        "panic: frexp: *float* at -e line 1.",
        "K600-151-STDERR-END",
        PERL_FAILURE,
        "K600-151-DONE",
    ]
)


class ParseTests(unittest.TestCase):
    def test_find_spawned_pid_matches_the_child_after_the_open(self):
        calls = gate.records(FOLLOW_TRACE)
        self.assertEqual(gate.find_spawned_pid(calls, "/opt/k600/netcat/nc"), 31)

    def test_missing_spawn_open_is_an_error(self):
        calls = gate.records(FOLLOW_TRACE)
        with self.assertRaises(gate.GateFailure) as raised:
            gate.find_spawned_pid(calls, "/opt/k600/zsh/zsh")
        self.assertEqual(raised.exception.stage, gate.TARGET)

    def test_pid_calls_select_one_process(self):
        calls = gate.records(SSHD_TRACE)
        self.assertEqual([call["pid"] for call in gate.pid_calls(calls, 42)], [42, 42, 42])
        self.assertEqual(
            [call["name"] for call in gate.pid_calls(calls, 42)],
            ["execve", "dup", "open"],
        )

    def test_first_failure_returns_the_first_errno_call(self):
        calls = gate.records(ZSH_FAILURE)
        failure = gate.first_failure(gate.pid_calls(calls, 52))
        self.assertIsNotNone(failure)
        self.assertEqual(failure["name"], "open")
        self.assertEqual(failure["errno"], 2)
        self.assertIn("functions.zwc", failure["args"])

    def test_first_failure_is_none_without_errno(self):
        calls = gate.records(PERL_FAILURE)
        self.assertIsNone(gate.first_failure(gate.pid_calls(calls, 41)))

    def test_path_calls_find_the_open_for_a_fixture(self):
        calls = gate.records(ZSH_FAILURE)
        found = gate.path_calls(gate.pid_calls(calls, 52), "/opt/k600/zsh/functions.zwc")
        self.assertEqual(len(found), 1)
        self.assertEqual(found[0]["ret"], -2)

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
            "nanosleep", gate.between(GUEST, "K600-151-STDERR-END\\n", "K600-151-DONE")
        )


class JudgeTests(unittest.TestCase):
    def perl_spec(self):
        return gate.PACKAGE_CASES["perl"]

    def test_perl_panic_is_judged_green(self):
        verdict = gate.judge_package(
            self.perl_spec(),
            gate.records(PERL_FAILURE),
            41,
            "",
            "panic: frexp: *float* at -e line 1.",
            255,
        )
        self.assertEqual(verdict["pid"], 41)
        self.assertIsNone(verdict["failing"])
        self.assertTrue(verdict["exit_reproduced"])

    def test_wrong_exit_is_rejected(self):
        with self.assertRaises(gate.GateFailure) as raised:
            gate.judge_package(
                self.perl_spec(),
                gate.records(PERL_FAILURE),
                41,
                "",
                "panic: frexp: *float* at -e line 1.",
                0,
            )
        self.assertEqual(raised.exception.stage, gate.TARGET)
        self.assertIn("exit", raised.exception.detail)

    def test_missing_symptom_is_rejected(self):
        with self.assertRaises(gate.GateFailure):
            gate.judge_package(
                self.perl_spec(),
                gate.records(PERL_FAILURE),
                41,
                "",
                "no panic here",
                255,
            )

    def test_missing_failure_records_are_rejected(self):
        with self.assertRaises(gate.GateFailure) as raised:
            gate.judge_package(
                self.perl_spec(),
                [],
                41,
                "",
                "panic: frexp: *float*",
                255,
            )
        self.assertEqual(raised.exception.stage, gate.TARGET)

    def test_zsh_library_failure_names_the_zwc_open_errno(self):
        verdict = gate.judge_package(
            gate.PACKAGE_CASES["zsh"],
            gate.records(ZSH_FAILURE),
            52,
            "zsh-fn-not-loaded",
            "function definition file not found",
            1,
        )
        self.assertEqual(verdict["failing"]["name"], "open")
        self.assertEqual(verdict["failing"]["errno"], 2)
        self.assertIn("functions.zwc", verdict["failing"]["args"])

    def test_netcat_asprintf_failure_names_the_write(self):
        message = "nc: asprintf: Function not implemented\n"
        verdict = gate.judge_netcat(
            gate.PACKAGE_CASES["netcat"],
            gate.records(NETCAT_FAILURE),
            31,
            "",
            message,
            1,
        )
        self.assertEqual(verdict["outcome"], "asprintf-enosys")
        self.assertEqual(verdict["write"]["ret"], len(message))

    def test_netcat_silent_failure_is_rejected(self):
        with self.assertRaises(gate.GateFailure):
            gate.judge_netcat(
                gate.PACKAGE_CASES["netcat"],
                gate.records(NETCAT_FAILURE),
                31,
                "",
                "something else",
                1,
            )

    def test_find_writer_pid_matches_the_output_length(self):
        calls = gate.records(FOLLOW_TRACE)
        self.assertEqual(gate.find_writer_pid(calls, "x" * 39), 31)

    def test_follow_pid_prefers_the_needle_path(self):
        calls = gate.records(FOLLOW_TRACE + "\n" + line(31, 20, 79, "open", '"file:/opt/k600/gawk/input.txt", 0x1d, 0x1', 7))
        self.assertEqual(
            gate.follow_pid(
                gate.PACKAGE_CASES["gawk"], calls, "0 0\n", ""
            ),
            31,
        )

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
