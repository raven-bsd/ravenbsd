#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Unit tests for the S802 serial capture helpers."""

import importlib.util
import sys
from pathlib import Path

sys.dont_write_bytecode = True


def load_module():
    path = Path(__file__).with_name("measure.py")
    spec = importlib.util.spec_from_file_location("boot_measure", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_serial_argv_replaces_the_placeholder():
    module = load_module()
    assert module.serial_argv(["-serial", "@SERIAL@"], "/tmp/s.sock") == [
        "-serial",
        "unix:/tmp/s.sock,server=on,wait=off",
    ]


def test_redact_removes_the_password():
    module = load_module()
    assert module.redact("Password: raven", "raven") == "Password: <redacted>"
    assert module.redact("no secret here", "raven") == "no secret here"


def test_redact_keeps_the_raven_prompt():
    module = load_module()
    assert module.redact("raven# ", "raven") == "raven# "
    assert module.redact("\u001b[38;5;183mraven# \u001b[0m", "raven").endswith("raven# \u001b[0m")


def test_dialogue_sends_user_then_password_then_completes():
    module = load_module()
    dialogue = module.Dialogue()
    assert dialogue.feed(b"boot\nlogin: ") == ["login"]
    assert dialogue.feed(b"Password: ") == ["password"]
    assert dialogue.feed(b"Welcome\nraven# ") == ["complete"]
    assert dialogue.login_sent


def test_dialogue_does_not_complete_without_the_prompt():
    module = load_module()
    dialogue = module.Dialogue()
    dialogue.feed(b"login: ")
    dialogue.feed(b"Password: ")
    dialogue.feed(b"Welcome to the RavenBSD console.\n")
    assert not dialogue.complete


if __name__ == "__main__":
    tests = [value for name, value in sorted(globals().items()) if name.startswith("test_")]
    for test in tests:
        test()
    print("measure_ut: PASS (%d tests)" % len(tests))
