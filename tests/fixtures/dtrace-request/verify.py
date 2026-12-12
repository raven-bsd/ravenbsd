#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Verify real storage reports and reject transport-loss/truncation false positives."""

import argparse
from pathlib import Path
import re
import subprocess
import tempfile


def report(path):
    result = subprocess.run(
        ["cargo", "run", "-q", "-p", "raven-dtrace", "--", "report", str(path)],
        capture_output=True, text=True, check=False,
    )
    assert result.returncode in (0, 3), result.stderr
    return result.stdout


def verify(path, completed, disk, pager=False, failed=False, joined=False):
    text = report(path)
    assert "health=clean" in text, text
    assert "transcript_missing=Some(0) malformed=0 clipped=0" in text, text
    roots = text.split("\nroot=")
    reads = [
        root for root in roots[1:]
        if ("pager:begin other" in root if pager else "syscall:entry other" in root and "op=107 " in root)
    ]
    if joined:
        assert pager and completed and len(reads) == 2, text
        joiners = [root for root in reads if re.search(r"pager:branch .*aux=2", root)]
        owners = [root for root in reads if re.search(r"pager:branch .*aux=3", root)]
        assert len(joiners) == len(owners) == 1, text
        joiner = joiners[0]
        assert "wait:park other" in joiner and "parent=3:" in joiner, joiner
        assert re.search(r"pager:end .*status=0 aux=1", joiner), joiner
        assert "ipc:queue" not in joiner, "joiner issued a second owner call"
        assert "completed status=0" in joiner, joiner
        reads = owners
    assert len(reads) == 1, text
    read = reads[0]
    assert "ipc:queue other" in read, read
    assert "wait:park other" in read, read
    if not pager:
        assert "peer=file " in read and "wait:park file" in read, read
        assert "ipc:receive file" in read and "peer=ufs " in read, read
    if completed:
        if pager:
            assert "pager:branch other" in read and "aux=3" in read, read
            end = re.search(r"pager:end other .*?status=0 aux=(\d+)", read)
            assert end and end[1] == ("5" if failed else "1"), read
            assert "parent=3:" in read, read
            completion = read.rindex("ipc:complete other")
            assert completion < read.index("pager:end other"), read
            assert "status=0" in read[completion:].splitlines()[0], read
            if failed:
                assert "failed status=0 (no errno available)" in read, read
                assert "completed status=0" not in read, read
            else:
                assert "completed status=0" in read, read
        else:
            assert "completed status=0" in read and "syscall:return other" in read, read
        assert "block:start " in read and "block:end " in read, read
        assert "wait:ready other" in read and "wait:resume other" in read, read
        actor = "other" if pager else "file"
        receive = re.search(rf"ipc:receive {actor} .*?id=(\d+) .*?peer=ufs pid=(\d+) tid=(\d+)", read)
        handler = re.search(rf"ipc:handler {actor} .*?id=(\d+) .*?peer=ufs pid=(\d+) tid=(\d+)", read)
        assert receive and handler, read
        assert receive.groups()[:2] == handler.groups()[:2], read
        assert receive[3] != handler[3], "worker handoff did not change TID"
        assert ("peer=disk " in read) == disk, read
        if disk:
            assert read.index("block:start ") < read.index("peer=disk ")
            assert read.rindex("peer=disk ") < read.index("block:end ")
    else:
        assert "park-observed park_age_at_cut_ns=" in read, read
        assert "no reply observed before cutoff" in read, read
        assert "completed status=0" not in read and "block:end " not in read, read
    lines = path.read_text().splitlines(keepends=True)
    with tempfile.TemporaryDirectory(prefix="dtrace-negative-", dir="/tmp/opencode") as directory:
        missing = Path(directory) / "missing.log"
        # Remove a genuine event without altering BEGIN/END or their valid CRCs.
        index = next(i for i, line in enumerate(lines) if line.startswith("DTR1 EV "))
        missing.write_text("".join(lines[:index] + lines[index + 1:]))
        lossy = report(missing)
        assert "health=lossy" in lossy, lossy
        assert "park-observed park_age_at_cut_ns=" not in lossy, lossy
        truncated = Path(directory) / "truncated.log"
        truncated.write_text("".join(line for line in lines if not line.startswith("DTR1 END ")))
        incomplete = report(truncated)
        assert "health=incomplete" in incomplete, incomplete
        assert "park-observed park_age_at_cut_ns=" not in incomplete, incomplete
    print(f"{path}: clean {'completed' if completed else 'held'} chain; loss/truncation negatives passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("--completed", action="store_true")
    parser.add_argument("--disk", action="store_true")
    parser.add_argument("--pager", action="store_true")
    parser.add_argument("--failed", action="store_true")
    parser.add_argument("--joined", action="store_true")
    args = parser.parse_args()
    verify(args.log, args.completed, args.disk, args.pager, args.failed, args.joined)
