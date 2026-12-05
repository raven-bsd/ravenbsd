# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

"""Pytest entry points for the S85p USB keyboard console gate harness.

The harness itself is `gate.py`; these tests pin the pure pieces the QEMU run
depends on so `python3 -m pytest tests/boot/0.1.0-usb-keyboard` executes real
checks instead of collecting nothing.
"""

from __future__ import annotations

from pathlib import Path

import gate


def test_key_names_cover_the_login_dialogue() -> None:
    assert gate.key_name("r") == "r"
    assert gate.key_name("8") == "8"
    assert gate.key_name(" ") == "spc"
    assert gate.key_name("-") == "minus"
    assert gate.key_name("R") == "shift-r"
    assert gate.key_sequence("root") == ["r", "o", "o", "t", "ret"]


def test_input_events_route_to_the_usb_keyboard_display() -> None:
    event = gate.input_event_command("ret", True)
    assert event["arguments"]["device"] == "video0"
    assert event["arguments"]["events"][0]["data"]["down"] is True


def test_serial_stage_follows_the_login_sequence() -> None:
    assert gate.console_stage("booting\n") == gate.BOOT
    assert gate.console_stage("booting\nlogin: ") == gate.BOOT
    assert gate.console_stage("login: root\nPassword: ") == gate.INPUT
    assert gate.console_stage("login: root\nraven# ") == gate.LOGIN
    assert gate.console_stage("raven# echo s85p-usb-ok\ns85p-usb-ok\n") == gate.MARKER


def test_wrong_password_is_typed_only_by_the_mutation_cell() -> None:
    assert gate.password_for("raven", "none") == "raven"
    assert gate.password_for("raven", "wrong-password") == "wrong"


def test_qemu_uses_a_routed_usb_keyboard_and_output_only_serial() -> None:
    argv = gate.qemu_argv(
        "x86_64",
        "tcg",
        Path("image.img"),
        Path("vars.fd"),
        Path("code.fd"),
        Path("serial.log"),
        Path("qmp.sock"),
    )
    assert "usb-kbd,display=video0" in argv
    assert argv[argv.index("-serial") + 1] == "file:serial.log"
    assert "-display" in argv and argv[argv.index("-display") + 1] == "none"
