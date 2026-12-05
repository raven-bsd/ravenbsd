#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Pi 4 in-place update and rollback gate on disposable image copies.

The gate proves the S864 update contract without touching the source image:

* ``--check`` and ``--dry-run`` (including ``--backup``) leave the copy untouched
  and create no backup;
* a real update injects a UFS file and a FAT file and records a backup whose
  hash is the exact pre-update hash;
* a write failure after the backup point exits non-zero and restores the copy
  byte-for-byte from ``--backup``;
* a corrupt/truncated source fails before any write and keeps its hash;
* the update runs again after a restore.

Every script invocation receives a copy under the temporary work directory.
The source image is only read and hashed; its hash is checked after every case.
"""

from __future__ import annotations

import argparse
import hashlib
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SCRIPT = ROOT / "scripts" / "pi4-update.sh"
DEFAULT_IMAGE = ROOT / "build" / "aarch64" / "ravenbsd-pi4-0.1.0.img"
PAYLOAD = HERE / "fixtures" / "update-payload.txt"
UFS_DEST = "/etc/raven/update-payload.txt"
FAT_DEST = "s864.txt"

LAYOUT = re.compile(r"fat=(\d+)\+(\d+) ufs=(\d+)\+(\d+)")
SECTOR = 512
RUNBOOK_FILES = (
    "runbook-serial.md",
    "runbook-hdmi-console.md",
    "runbook-usb-keyboard.md",
    "runbook-eink.md",
)
RUNBOOK_SECTIONS = (
    "Prerequisites",
    "Commands",
    "Expected output",
    "Evidence checklist",
    "Abort and recovery",
    "Artifact paths",
)


class CaseFailure(Exception):
    """A gate case observed a result that violates the update contract."""


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def parse_layout(text: str) -> dict[str, int]:
    match = LAYOUT.search(text)
    if not match:
        raise CaseFailure("update output has no 'fat=<start>+<sectors> ufs=...' layout line")
    fat_start, fat_sectors, ufs_start, ufs_sectors = (int(value) for value in match.groups())
    return {
        "fat_offset": fat_start * SECTOR,
        "fat_bytes": fat_sectors * SECTOR,
        "ufs_offset": ufs_start * SECTOR,
        "ufs_bytes": ufs_sectors * SECTOR,
    }


def backup_of(image: Path) -> Path:
    return image.with_name(image.name + ".upd1-backup")


class Recorder:
    """Run commands, keep their exact output and return the result."""

    def __init__(self) -> None:
        self.lines: list[str] = []

    def log(self, text: str) -> None:
        self.lines.append(text)

    def run(
        self, argv: list[str], timeout: int, binary: bool = False
    ) -> subprocess.CompletedProcess:
        self.log("$ " + " ".join(argv))
        result = subprocess.run(argv, cwd=ROOT, capture_output=True, timeout=timeout)
        if binary:
            self.log(f"<{len(result.stdout)} bytes> exit={result.returncode}")
        else:
            text = (result.stdout + result.stderr).decode("utf-8", "replace")
            self.log(text.rstrip("\n") + f"\nexit={result.returncode}")
        return result

    def text(self, result: subprocess.CompletedProcess) -> str:
        return (result.stdout + result.stderr).decode("utf-8", "replace")

    def write(self, path: Path | None) -> None:
        if path is None:
            return
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("\n".join(self.lines) + "\n", encoding="utf-8")


def update(rec: Recorder, *args: str, timeout: int = 240) -> subprocess.CompletedProcess:
    return rec.run(["sh", "scripts/pi4-update.sh", *args], timeout)


def require(condition: bool, message: str) -> None:
    if not condition:
        raise CaseFailure(message)


def fresh_copy(source: Path, work: Path, name: str) -> tuple[Path, str]:
    copy = work / name
    shutil.copyfile(source, copy)
    return copy, sha256_file(copy)


def check_read_only(ctx: dict, rec: Recorder) -> None:
    copy, before = fresh_copy(ctx["source"], ctx["work"], "check.img")
    result = update(rec, "--check", "-i", str(copy))
    require(result.returncode == 0, f"--check exited {result.returncode}")
    require(sha256_file(copy) == before, "--check changed the image copy")
    require(not backup_of(copy).exists(), "--check created a backup")


def dry_run_read_only(ctx: dict, rec: Recorder) -> None:
    copy, before = fresh_copy(ctx["source"], ctx["work"], "dry-run.img")
    result = update(
        rec,
        "--dry-run",
        "--backup",
        "-i",
        str(copy),
        "--file",
        f"{PAYLOAD}:{UFS_DEST}",
    )
    require(result.returncode == 0, f"--dry-run exited {result.returncode}")
    require(sha256_file(copy) == before, "--dry-run changed the image copy")
    # A dry run plans writes; --backup must not turn it into a 500 MiB copy.
    require(not backup_of(copy).exists(), "--dry-run --backup created a backup")


def read_ufs(rec: Recorder, image: Path, layout: dict[str, int], path: str) -> bytes:
    result = rec.run(
        [
            "cargo",
            "run",
            "-q",
            "-p",
            "ufs-inject",
            "--",
            "--offset",
            str(layout["ufs_offset"]),
            "--size",
            str(layout["ufs_bytes"]),
            str(image),
            "cat",
            path,
        ],
        timeout=120,
        binary=True,
    )
    require(result.returncode == 0, f"ufs-inject cat {path} exited {result.returncode}")
    return result.stdout


def read_fat(rec: Recorder, image: Path, layout: dict[str, int], path: str) -> bytes:
    result = rec.run(
        ["mtype", "-i", f"{image}@@{layout['fat_offset']}", f"::/{path}"],
        timeout=60,
        binary=True,
    )
    require(result.returncode == 0, f"mtype {path} exited {result.returncode}")
    return result.stdout


def real_update(ctx: dict, rec: Recorder) -> None:
    copy, before = fresh_copy(ctx["source"], ctx["work"], "update.img")
    result = update(
        rec,
        "-i",
        str(copy),
        "--backup",
        "--file",
        f"{PAYLOAD}:{UFS_DEST}",
        "--fat",
        f"{PAYLOAD}:{FAT_DEST}",
    )
    require(result.returncode == 0, f"real update exited {result.returncode}")
    after = sha256_file(copy)
    require(after != before, "real update did not change the image copy")
    backup = backup_of(copy)
    require(backup.is_file(), "real update did not create the --backup file")
    require(sha256_file(backup) == before, "backup is not the exact pre-update image")
    layout = parse_layout(rec.text(result))
    payload = PAYLOAD.read_bytes()
    require(read_ufs(rec, copy, layout, UFS_DEST) == payload, "UFS payload did not read back")
    require(read_fat(rec, copy, layout, FAT_DEST) == payload, "FAT payload did not read back")
    ctx["restored_copy"] = copy


def failed_update_restore(ctx: dict, rec: Recorder) -> None:
    copy = ctx["restored_copy"]
    backup = backup_of(copy)
    require(backup.is_file(), "pre-update backup is missing before the failure case")
    shutil.copyfile(backup, copy)
    before = sha256_file(copy)
    # mcopy cannot resolve a target directory that does not exist, so this is a
    # real write failure after backup_target has already saved the image.
    result = update(
        rec,
        "-i",
        str(copy),
        "--backup",
        "--fat",
        f"{PAYLOAD}:nodir/{FAT_DEST}",
    )
    output = rec.text(result)
    require(result.returncode != 0, "failed update exited zero")
    require("pi4-update: FAIL" in output, "failed update did not report FAIL")
    require("pi4-update: restored" in output, "failed update did not run the restore path")
    require(sha256_file(copy) == before, "failed update did not restore the pre-update hash")


def corrupt_truncated(ctx: dict, rec: Recorder) -> None:
    truncated = ctx["work"] / "truncated.img"
    truncated.write_bytes(ctx["source"].read_bytes()[:4096])
    before = sha256_file(truncated)
    result = update(
        rec, "-i", str(truncated), "--backup", "--file", f"{PAYLOAD}:{UFS_DEST}"
    )
    require(result.returncode != 0, "truncated source update exited zero")
    require(sha256_file(truncated) == before, "truncated source update changed the copy")
    require(not backup_of(truncated).exists(), "truncated source reached the backup point")

    corrupt = ctx["work"] / "corrupt.img"
    shutil.copyfile(ctx["source"], corrupt)
    with open(corrupt, "r+b") as handle:
        handle.seek(510)
        handle.write(b"\x00\x00")
    before = sha256_file(corrupt)
    result = update(rec, "-i", str(corrupt), "--backup", "--file", f"{PAYLOAD}:{UFS_DEST}")
    require(result.returncode != 0, "corrupt source update exited zero")
    require(sha256_file(corrupt) == before, "corrupt source update changed the copy")
    require(not backup_of(corrupt).exists(), "corrupt source reached the backup point")


def rerun_after_restore(ctx: dict, rec: Recorder) -> None:
    copy = ctx["restored_copy"]
    before = sha256_file(copy)
    result = update(
        rec,
        "-i",
        str(copy),
        "--backup",
        "--file",
        f"{PAYLOAD}:{UFS_DEST}",
        "--fat",
        f"{PAYLOAD}:{FAT_DEST}",
    )
    require(result.returncode == 0, f"update after restore exited {result.returncode}")
    require(sha256_file(copy) != before, "update after restore did not change the copy")
    require(
        sha256_file(backup_of(copy)) == before,
        "update after restore did not back up the restored image",
    )


def runbooks(ctx: dict, rec: Recorder) -> None:
    directory = ctx["runbook_dir"]
    require(directory is not None, "--case runbooks needs --runbook-dir")
    for name in RUNBOOK_FILES:
        path = directory / name
        require(path.is_file(), f"runbook missing: {name}")
        text = path.read_text(encoding="utf-8")
        for section in RUNBOOK_SECTIONS:
            require(section in text, f"{name} lacks the '{section}' section")


CASES = (
    ("check-read-only", check_read_only),
    ("dry-run-read-only", dry_run_read_only),
    ("real-update", real_update),
    ("failed-update-restore", failed_update_restore),
    ("corrupt-truncated", corrupt_truncated),
    ("rerun-after-restore", rerun_after_restore),
)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("-i", "--image", type=Path, default=DEFAULT_IMAGE)
    parser.add_argument(
        "--case",
        default="all",
        choices=("all", *(name for name, _ in CASES), "runbooks"),
    )
    parser.add_argument("--evidence-dir", type=Path)
    parser.add_argument("--runbook-dir", type=Path)
    args = parser.parse_args(argv)

    source = args.image
    if not source.is_file():
        print(f"pi4-update-tests: FAIL image not found: {source}", file=sys.stderr)
        print("  build it with tests/boot/pi4-image/run.sh first", file=sys.stderr)
        return 1
    source_hash = sha256_file(source)
    rec = Recorder()
    rec.log(f"source {source} sha256={source_hash}")

    work = Path(tempfile.mkdtemp(prefix="pi4-update-tests."))
    ctx = {"source": source, "work": work, "runbook_dir": args.runbook_dir}
    selected = CASES if args.case == "all" else tuple(
        (name, fn) for name, fn in CASES if name == args.case
    )
    if args.case == "runbooks":
        selected = (("runbooks", runbooks),)
    elif args.case == "all" and args.runbook_dir is not None:
        selected = (*CASES, ("runbooks", runbooks))
    evidence_log = (args.evidence_dir / "tests.log") if args.evidence_dir else None
    try:
        for name, case in selected:
            print(f"pi4-update-tests: case {name}")
            case(ctx, rec)
            require(
                sha256_file(source) == source_hash,
                f"case {name} changed the source image",
            )
    except (CaseFailure, subprocess.TimeoutExpired, OSError) as error:
        if evidence_log:
            rec.write(evidence_log)
        tail = "\n".join(rec.lines[-20:])
        print(f"pi4-update-tests: FAIL {error}\n{tail}", file=sys.stderr)
        return 1
    finally:
        shutil.rmtree(work, ignore_errors=True)

    if evidence_log:
        rec.write(evidence_log)
    print(
        f"pi4-update-tests: PASS cases={len(selected)} "
        f"image={source.name} sha256={source_hash}"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
