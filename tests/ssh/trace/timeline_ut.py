#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Unit tests for the K432 trace timeline parser.

Run with ``python3 tests/ssh/trace/timeline_ut.py``.  The fixture logs are the
controlled inputs; ``K432_SERVER_LOG`` etc. select a mutated fixture for the
negative check without changing the parser.
"""

from __future__ import annotations

import os
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
FIXTURES = HERE / "fixtures"
sys.path.insert(0, str(HERE))

import timeline  # noqa: E402


def fixture(name: str) -> str:
    return (FIXTURES / name).read_text(encoding="utf-8")


def parse(*, client: str = "client.log", server: str = "server.log",
          serial: str = "serial.log", qemu: str = "qemu-trace.log",
          strace: str = "host.strace") -> dict:
    client = os.environ.get("K432_CLIENT_LOG", client)
    server = os.environ.get("K432_SERVER_LOG", server)
    serial = os.environ.get("K432_SERIAL_LOG", serial)
    qemu = os.environ.get("K432_QEMU_TRACE", qemu)
    strace = os.environ.get("K432_STRACE", strace)
    return timeline.build_timeline(
        client_log=fixture(client), server_log=fixture(server),
        serial_log=fixture(serial), qemu_trace=fixture(qemu),
        strace_log=fixture(strace))


class TimelineTest(unittest.TestCase):
    def test_the_confirmation_traverses_every_hop(self) -> None:
        result = parse()
        self.assertTrue(result["delivered"])
        self.assertEqual(result["stopping_hop"], "none")
        self.assertEqual(result["confirmation"]["wire_len"], 60)
        self.assertEqual(result["confirmation"]["auth_overhead"], 16)
        self.assertEqual(result["confirmation"]["plaintext_len"], 44)
        self.assertEqual([hop["hop"] for hop in result["hops"]],
                         ["client-send", "sshd-read", "sshd-write", "netd-dispatch",
                          "virtio-tx", "client-read", "client-channel"])
        self.assertTrue(all(hop["observed"] for hop in result["hops"]))
        self.assertEqual(result["netd"]["confirmation"]["len"], 60)
        self.assertEqual(result["strace"]["confirmation_read"]["return"], 60)
        self.assertTrue(result["virtio"]["confirmation"])

    def test_the_boot_traffic_is_outside_the_trace_window(self) -> None:
        result = parse()
        self.assertEqual(len(result["netd"]["writes"]), 1)
        self.assertEqual(result["netd"]["writes"][0]["len"], 60)

    def test_a_missing_sshd_write_stops_at_sshd_write(self) -> None:
        result = parse(server="server-no-confirm.log")
        self.assertFalse(result["delivered"])
        self.assertEqual(result["stopping_hop"], "sshd-write")

    def test_a_missing_netd_write_stops_at_netd_dispatch(self) -> None:
        result = parse(serial="serial-no-netd.log")
        self.assertFalse(result["delivered"])
        self.assertEqual(result["stopping_hop"], "netd-dispatch")

    def test_a_missing_client_receive_stops_at_client_read(self) -> None:
        result = parse(client="client-no-receive.log")
        self.assertFalse(result["delivered"])
        self.assertEqual(result["stopping_hop"], "client-read")

    def test_the_classic_cipher_authentication_is_subtracted(self) -> None:
        result = parse(client="client-ctr.log")
        self.assertEqual(result["client"]["cipher"], "aes256-ctr")
        self.assertEqual(result["confirmation"]["auth_overhead"], 32)
        self.assertEqual(result["confirmation"]["plaintext_len"], 60 - 32)


if __name__ == "__main__":
    unittest.main(verbosity=2)
