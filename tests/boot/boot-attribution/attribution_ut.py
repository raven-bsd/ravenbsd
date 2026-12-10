#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Deterministic tests for the S802 phase-attribution parser.

Run: python3 tests/boot/boot-attribution/attribution_ut.py
"""

import importlib.util
import sys
from pathlib import Path

sys.dont_write_bytecode = True

HERE = Path(__file__).with_name("attribution.py")
FIXTURES = Path(__file__).resolve().parents[2] / "fixtures" / "boot-attribution"


def load_module():
    spec = importlib.util.spec_from_file_location("boot_attribution", HERE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def serial(name):
    module = load_module()
    return module.Transcript.from_serial((FIXTURES / name).read_text(encoding="utf-8"))


def timed(name):
    module = load_module()
    return module.Transcript.from_jsonl((FIXTURES / name).read_text(encoding="utf-8"))


def test_fail_welcome_names_last_and_first():
    module = load_module()
    result = module.attribute(serial("fail-welcome.serial"))
    assert result["boot"] == "FAIL"
    assert result["last_completed"]["phase"] == "welcome"
    assert result["last_completed"]["operation"] == (
        "login completed and the console welcome banner was printed"
    )
    assert result["last_completed"]["line"] == "Welcome to the RavenBSD console."
    assert result["first_missing"]["phase"] == "prompt"
    assert result["first_missing"]["reason"] == (
        'brush prompt "raven# " written not observed'
    )


def test_pass_prompt_is_success():
    module = load_module()
    result = module.attribute(serial("pass-prompt.serial"))
    assert result["boot"] == "PASS"
    assert result["last_completed"]["phase"] == "prompt"
    assert result["first_missing"]["phase"] is None
    assert result["first_missing"]["reason"] == "none"


def test_fail_login_stops_at_auth_prompt():
    module = load_module()
    result = module.attribute(serial("fail-login.serial"))
    assert result["boot"] == "FAIL"
    assert result["last_completed"]["phase"] == "auth_prompt"
    assert result["first_missing"]["phase"] == "auth_password"


def test_panic_is_terminal_and_named():
    module = load_module()
    result = module.attribute(serial("fail-panic.serial"))
    assert result["boot"] == "FAIL"
    assert result["last_completed"]["phase"] == "auth_password"
    assert result["first_missing"]["terminal_line"] == (
        "PANIC: brush startup fault at pc=0x401000"
    )
    assert "terminal event" in result["first_missing"]["reason"]


def test_out_of_order_prompt_is_not_success():
    module = load_module()
    text = "raven# \nloader: RavenBSD loader 0.1 (aarch64)\n"
    result = module.attribute(module.Transcript.from_serial(text))
    assert result["boot"] == "FAIL"
    assert result["last_completed"]["phase"] == "loader"
    assert result["out_of_order"]


def test_exclusive_cost_intervals_sum_to_capture_span():
    module = load_module()
    result = module.attribute(timed("timed-fail-welcome.jsonl"))
    costs = result["costs"]
    assert costs is not None
    by_phase = {row["phase"]: row["duration_ns"] for row in costs}
    assert by_phase["loader"] == 100_000_000
    assert by_phase["kernel"] == 100_000_000
    assert by_phase["services"] == 200_000_000
    assert by_phase["getty"] == 200_000_000
    assert by_phase["auth_prompt"] == 200_000_000
    assert by_phase["auth_password"] == 200_000_000
    assert by_phase["welcome"] == 900_000_000
    assert sum(by_phase.values()) == 1_900_000_000


def test_service_decomposition_is_not_added_to_phase_total():
    module = load_module()
    result = module.attribute(timed("timed-fail-welcome.jsonl"))
    phases = {row["phase"]: row["duration_ns"] for row in result["costs"]}
    timing = result["services"]["timing"]
    assert timing and timing[0]["name"] == "logd"
    ready = int(timing[0]["fields"]["ready"])
    start = int(timing[0]["fields"]["start"])
    # The service row is a decomposition inside the services phase; it is never
    # added again to the phase total.
    assert ready - start > 0
    assert phases["services"] == 200_000_000


def test_missing_counters_are_reported_as_gaps():
    module = load_module()
    result = module.attribute(serial("fail-welcome.serial"))
    gaps = {gap["counter"] for gap in result["counter_gaps"]}
    assert "ipc-router-stage" in gaps
    assert "capture-slot-pool" in gaps
    assert "sched-pagefault" in gaps
    assert "kstat" in gaps
    assert "dtrace-syscall" in gaps
    assert "thread-id-correlation" in gaps


def test_ipc_stage_counters_are_parsed_read_only():
    module = load_module()
    result = module.attribute(serial("pass-trace.serial"))
    assert len(result["ipc"]["reads"]) == 1
    assert result["ipc"]["reads"][0]["wait"] == 4
    assert len(result["ipc"]["calls"]) == 1
    assert result["ipc"]["calls"][0]["total"] == 14
    assert result["ipc"]["sends"][0]["status"] == 0
    assert result["ipc"]["capture_done"][0]["acquires"] == 4
    assert result["ipc"]["capture_exit"][0]["captures"] == 2
    assert result["ipc"]["last"]["stage"] == "capture-exit"
    gaps = {gap["counter"] for gap in result["counter_gaps"]}
    assert "ipc-router-stage" not in gaps
    assert "capture-slot-pool" not in gaps


def test_dtrace_records_remove_the_trace_gap():
    module = load_module()
    text = (
        "loader: RavenBSD loader 0.1 (x86_64)\n"
        "RavenBSD kernel 0.1 (x86_64) deadbeef 2026-12-05\n"
        "svcd: getty up\n"
        "login:\n"
        "Password:\n"
        "Welcome to the RavenBSD console.\n"
        "raven# \n"
        "cpu=0 probe=1 tid=7 syscall=1 ts=10 args=0x1,0x2,0x0,0x0\n"
        "cpu=0 probe=2 tid=7 syscall=1 ret=1 errno=0 ts=11\n"
    )
    result = module.attribute(module.Transcript.from_serial(text))
    gaps = {gap["counter"] for gap in result["counter_gaps"]}
    assert "dtrace-syscall" not in gaps
    assert result["correlation"]["tids"] == ["7"]


def test_process_correlation_is_recorded():
    module = load_module()
    text = (
        "process: starting /init\n"
        "process: /init entry=0x401000 sp=0x7fffffffde50\n"
        "loader: RavenBSD loader 0.1 (aarch64)\n"
    )
    result = module.attribute(module.Transcript.from_serial(text))
    assert result["correlation"]["processes"][0]["command"] == "/init"
    assert result["correlation"]["processes"][1]["entry"] == "401000"


def test_mutation_dropping_the_prompt_turns_success_into_failure():
    module = load_module()
    text = (FIXTURES / "pass-prompt.serial").read_text(encoding="utf-8")
    mutated = text.replace("raven# \n", "")
    result = module.attribute(module.Transcript.from_serial(mutated))
    assert result["boot"] == "FAIL"
    assert result["last_completed"]["phase"] == "welcome"


def test_mutation_early_prompt_does_not_fake_success():
    module = load_module()
    text = (FIXTURES / "pass-prompt.serial").read_text(encoding="utf-8")
    mutated = "raven# \n" + text
    result = module.attribute(module.Transcript.from_serial(mutated))
    assert result["boot"] == "FAIL"
    assert result["out_of_order"]


if __name__ == "__main__":
    tests = [value for name, value in sorted(globals().items()) if name.startswith("test_")]
    for test in tests:
        test()
    print("attribution_ut: PASS (%d tests)" % len(tests))
