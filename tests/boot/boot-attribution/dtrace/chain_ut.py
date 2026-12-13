#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Deterministic tests for the S804 chain validator.

Every negative fixture is a mutation of the real contract: a missing target, an
unfiltered record, a mislabelled getty tid, a missing probe or a missing brush
process. `S804_MUTATION=skip-target|skip-tid|skip-probe` weakens the matching
check, so the corresponding negative test fails: that is the mutation proof.
"""

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import chain  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
FIXTURES = os.path.join(HERE, "..", "..", "..", "fixtures", "boot-attribution-dtrace")


def fixture(name):
    return chain.load_serial(os.path.join(FIXTURES, name))


def test_pass_chain_is_valid():
    result = chain.validate(fixture("pass-chain.serial"))
    assert result["verdict"] == "PASS", result["errors"]
    assert result["boot"] == "FAIL"
    assert result["target"] == 13
    assert result["target_tid"] == 44
    assert result["login_pid"] == 25
    assert result["brush_pid"] == 27
    assert "prompt write not observed" in result["chain"]["first_missing"]


def test_pass_prompt_clears_missing():
    result = chain.validate(fixture("pass-prompt.serial"))
    assert result["verdict"] == "PASS", result["errors"]
    assert result["boot"] == "PASS"
    assert result["chain"]["first_missing"] == "none"
    assert result["chain"]["prompt_written"] is True


def test_no_target_is_rejected():
    result = chain.validate(fixture("fail-no-target.serial"))
    assert result["verdict"] == "FAIL"
    assert any("target pid is zero" in error for error in result["errors"])


def test_unfiltered_record_is_rejected():
    result = chain.validate(fixture("fail-unfiltered.serial"))
    assert result["verdict"] == "FAIL"
    assert any("outside target" in error for error in result["errors"])


def test_mislabelled_tid_is_rejected():
    result = chain.validate(fixture("fail-mislabelled-tid.serial"))
    assert result["verdict"] == "FAIL"
    assert any("does not match target tid" in error for error in result["errors"])


def test_missing_probe_is_rejected():
    result = chain.validate(fixture("fail-probe-missing.serial"))
    assert result["verdict"] == "FAIL"
    assert any("probes 1 and 2" in error for error in result["errors"])


def test_no_brush_is_rejected():
    result = chain.validate(fixture("fail-no-brush.serial"))
    assert result["verdict"] == "FAIL"
    assert any("brush process" in error for error in result["errors"])


def test_last_operation_is_the_brush_read():
    result = chain.validate(fixture("pass-chain.serial"))
    last = result["chain"]["last_operation"]
    assert last is not None
    assert last["pid"] == 27
    assert last["name"] == "read"
    assert last["seq"] == 26


def test_error_records_are_included():
    result = chain.validate(fixture("pass-chain.serial"))
    assert result["errno_counts"].get("call:22") == 1
    assert result["errno_counts"].get("read:35") == 1


def inherited_fdmap_fixture():
    lines = fixture("pass-chain.serial")
    for index, line in enumerate(lines):
        if "__RAVEN_FDMAPRSH" in line:
            lines[index] = (
                's804: E seq=22 pid=27 ppid=13 tid=75 cpu=0 syscall=98 name=read '
                'args=0x19,0x0,0x1,0x0 path="" path_flags=0'
            )
    return lines + [
        "s804-collector: child pid=27 ppid=13 command=brush",
        "s804-collector: brush-read seq=22 pid=27 ppid=13 tid=75 handle=0x19",
    ]


def test_inherited_fdmap_requires_registry_parent_and_exact_observed_read():
    lines = inherited_fdmap_fixture()
    result = chain.validate(lines)
    assert result["verdict"] == "PASS", result["errors"]
    for old, new in [
        ("child pid=27 ppid=13", "child pid=27 ppid=99"),
        ("handle=0x19", "handle=0x20"),
        ("brush-read seq=22", "brush-read seq=99"),
        ("brush-read seq=22 pid=27 ppid=13 tid=75", "brush-read seq=22 pid=27 ppid=13 tid=76"),
    ]:
        result = chain.validate([line.replace(old, new) for line in lines])
        assert result["verdict"] == "FAIL", (old, result)


def main():
    tests = [
        test_pass_chain_is_valid,
        test_pass_prompt_clears_missing,
        test_no_target_is_rejected,
        test_unfiltered_record_is_rejected,
        test_mislabelled_tid_is_rejected,
        test_missing_probe_is_rejected,
        test_no_brush_is_rejected,
        test_last_operation_is_the_brush_read,
        test_error_records_are_included,
        test_inherited_fdmap_requires_registry_parent_and_exact_observed_read,
    ]
    failures = 0
    for test in tests:
        try:
            test()
        except AssertionError as error:
            failures += 1
            print("FAIL %s: %s" % (test.__name__, error))
    if failures:
        print("chain_ut: FAIL (%d/%d)" % (failures, len(tests)))
        return 1
    print("chain_ut: PASS (%d tests) mutation=%s" % (len(tests), chain.MUTATION or "none"))
    return 0


if __name__ == "__main__":
    sys.exit(main())
