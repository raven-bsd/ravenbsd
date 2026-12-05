# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

"""S801 aarch64 bootable dtrace diagnostic image gate.

Boot the isolated `dtrace-diag-aarch64` image, then drive the exact operator flow over
the serial console:

    dtrace -l                 # list the syscall entry and return probes
    dtrace -c                 # empty the ring before the controlled workload
    dtrace -e 1               # enable the syscall-entry probe
    dtrace -e 2               # enable the syscall-return probe
    /bin/dtrace-probe         # controlled workload; prints its own thread id
    dtrace -r 8 -t <tid>      # eight completed, thread-filtered calls + summary
    dtrace -d 1               # disable the entry probe
    dtrace -d 2               # disable the return probe
    dtrace -c                 # clear the rings
    dtrace -e 1               # enable entry and return tracing for the failure proof
    dtrace -e 2
    /bin/dtrace-probe         # workload ends with a deliberately failing syscall
    dtrace -r 128 -t <tid>    # completed calls, including return/errno
    dtrace -s                 # per-CPU ring statistics
    exit 0                    # the one-shot console ends the guest

The gate asserts the exact probe list lines, the enable lines, the probe's tid, eight
`syscall:::entry`/`syscall:::return` pairs for the first run, then the completed calls
of the second run: the failing syscall's `ret=-78 errno=78` line, a successful
`THREAD_SELF` return carrying the thread id, a summary whose `shown` count equals the
printed call lines, the per-CPU statistics and `init exited (0)`. A missing staged
`dtrace` fails the first expectation. Exit codes: 0 pass; 2 setup; 3 image; 10 boot;
11 list; 12 enable; 13 probe; 14 records; 15 summary; 16 guest exit; 17 panic;
18 return-record.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import select
import shutil
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
# The clone is reached through a workspace symlink; prjmgmt discovery walks the logical path.
LOGICAL_HERE = Path(os.path.abspath(__file__)).parent

SETUP = "setup"
IMAGE = "image"
BOOT = "boot"
LIST = "list"
ENABLE = "enable"
PROBE = "probe"
RECORDS = "records"
SUMMARY = "summary"
RETURN = "return-record"
GUEST_EXIT = "guest-exit"
PANIC = "panic"

EXIT_STAGE = {
    SETUP: 2,
    IMAGE: 3,
    BOOT: 10,
    LIST: 11,
    ENABLE: 12,
    PROBE: 13,
    RECORDS: 14,
    SUMMARY: 15,
    GUEST_EXIT: 16,
    PANIC: 17,
    RETURN: 18,
}

IMAGE_REL = Path("build") / "dtrace-diag" / "aarch64" / "esp.img"
DEFAULT_AAVMF_CODE = "/usr/share/AAVMF/AAVMF_CODE.fd"
DEFAULT_AAVMF_VARS = "/usr/share/AAVMF/AAVMF_VARS.fd"

PROMPT = r"^raven# $"
# Every complete line pattern ends with an explicit newline: `$` alone would also
# match the still-arriving tail of a line and could capture a truncated tid.
PROBE_LIST_ENTRY = r"^1 syscall entry\n"
PROBE_LIST_RETURN = r"^2 syscall return\n"
PROBE_ENABLED = r"^dtrace: probe {probe} enabled\n"
PROBE_DISABLED = r"^dtrace: probe {probe} disabled\n"
RINGS_CLEARED = r"^dtrace: rings cleared\n"
PROBE_TID = r"^dtrace-diag-aarch64-probe: tid=([1-9][0-9]*)\n"
PROBE_DONE = r"^dtrace-diag-aarch64-probe: done\n"
RING_STATS = r"^cpu 0: produced=[0-9]+ consumed=[0-9]+ dropped=[0-9]+ capacity=4096\n"
GUEST_EXITED = r"^init exited \(0\)\n"

# With `-p`/`-t` the consumer prints strace-style completed calls, not raw records.
STRACE_LINE = r"^\[pid=[0-9]+ ppid=[0-9]+ tid={tid}\] "
THREAD_SELF_CALL = r"^\[pid=[0-9]+ ppid=[0-9]+ tid={tid}\] thread_self\(.*\) = {tid}$"
FAILED_CALL = (
    r"^\[pid=[0-9]+ ppid=[0-9]+ tid={tid}\] unknown\(.*\) = -78 errno=78 "
    r"\(function not implemented\)$"
)

PANIC_PATTERN = r"(?i)kernel panic|panicked at|\bpanic:|EXCEPTION"
FORBIDDEN_PATTERN = r"(?i)dtrace: cannot|dtrace-diag-aarch64-probe: fail|rsh: .*not found"

IMAGE_TIMEOUT = 180
TOTAL_TIMEOUT = 120
BOOT_TIMEOUT = 60
STEP_TIMEOUT = 30
PROBE_TIMEOUT = 60
GUEST_EXIT_TIMEOUT = 30

OPERATOR_COMMANDS = [
    "dtrace -l",
    "dtrace -c",
    "dtrace -e 1",
    "dtrace -e 2",
    "/bin/dtrace-probe",
    "dtrace -r 8 -t <tid>",
    "dtrace -d 1",
    "dtrace -d 2",
    "dtrace -c",
    "dtrace -e 1",
    "dtrace -e 2",
    "/bin/dtrace-probe",
    "dtrace -r 128 -t <tid>",
    "dtrace -s",
    "exit 0",
]


class GateFailure(Exception):
    """One gate stage did not pass."""

    def __init__(self, stage: str, detail: str) -> None:
        super().__init__(f"{stage}: {detail}")
        self.stage = stage
        self.detail = detail


def log(message: str) -> None:
    print(f"s801: {message}", flush=True)


def utc_now() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def strip_ansi(data: bytes) -> str:
    text = data.decode("utf-8", "replace")
    text = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", text)
    # The serial line discipline emits CRLF; match complete lines the same way the
    # qtest harness does, with the carriage return removed.
    return text.replace("\r\n", "\n").replace("\r", "")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def git_head() -> str:
    result = subprocess.run(
        ["git", "rev-parse", "HEAD"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=15,
        check=False,
    )
    if result.returncode != 0:
        return ""
    return result.stdout.strip()


def find_prjmgmt(start: Path) -> Path | None:
    base = start
    while base != base.parent:
        candidate = base / "ravenbsd-prjmgmt"
        if (candidate / "tickets").is_dir():
            return candidate
        base = base.parent
    return None


def default_evidence_dir() -> Path:
    configured = os.environ.get("RAVEN_EVIDENCE_DIR")
    if configured:
        return Path(configured)
    found = find_prjmgmt(LOGICAL_HERE) or find_prjmgmt(ROOT)
    if found is None:
        raise GateFailure(SETUP, "cannot locate ravenbsd-prjmgmt; set RAVEN_EVIDENCE_DIR")
    return found / "tickets" / "evidence" / "artifacts" / "S801"


class Serial:
    """Line-oriented reader/writer over the guest serial console."""

    def __init__(self, process: subprocess.Popen, total_timeout: int) -> None:
        self.process = process
        self.fd = process.stdout.fileno()
        self.raw = bytearray()
        self.text = ""
        self.deadline = time.monotonic() + total_timeout

    def _drain(self, wait: float = 0.05) -> bool:
        ready, _, _ = select.select([self.fd], [], [], wait)
        if self.fd not in ready:
            return True
        chunk = os.read(self.fd, 65536)
        if not chunk:
            return False
        self.raw.extend(chunk)
        self.text = strip_ansi(bytes(self.raw))
        return True

    def expect(
        self,
        pattern: str,
        timeout: int,
        stage: str,
        since: int = 0,
    ) -> re.Match[str]:
        regex = re.compile(pattern, re.MULTILINE)
        forbidden = re.compile(FORBIDDEN_PATTERN, re.MULTILINE)
        panic = re.compile(PANIC_PATTERN)
        end = min(time.monotonic() + timeout, self.deadline)
        while True:
            match = regex.search(self.text, since)
            if match is not None:
                return match
            if panic.search(self.text):
                raise GateFailure(PANIC, "guest panicked")
            if forbidden.search(self.text, since):
                raise GateFailure(stage, "guest rejected the diagnostic flow")
            if self.process.poll() is not None:
                raise GateFailure(
                    stage,
                    f"QEMU exited with {self.process.returncode} before `{pattern}`",
                )
            if time.monotonic() >= end:
                raise GateFailure(stage, f"timeout {timeout}s waiting for `{pattern}`")
            if not self._drain():
                raise GateFailure(stage, "serial stream closed")

    def mark(self) -> int:
        return len(self.text)

    def send(self, text: str) -> None:
        assert self.process.stdin is not None
        self.process.stdin.write(text.encode("utf-8"))
        self.process.stdin.flush()


def qemu_argv(image: Path, code: Path, vars_path: Path) -> list[str]:
    return [
        "qemu-system-aarch64",
        "-M",
        "virt,gic-version=2",
        "-cpu",
        "cortex-a72",
        "-m",
        "512M",
        "-nographic",
        "-semihosting-config",
        "enable=on,target=native",
        "-no-reboot",
        "-drive",
        f"if=pflash,format=raw,readonly=on,file={code}",
        "-drive",
        f"if=pflash,format=raw,file={vars_path}",
        "-drive",
        f"format=raw,file={image}",
    ]


def build_image(image: Path) -> None:
    image_rel = image.relative_to(ROOT)
    argv = [
        "cargo",
        "xtask",
        "image",
        "--arch",
        "aarch64",
        "--profile",
        "dtrace-diag-aarch64",
        "--output",
        str(image_rel),
    ]
    log(f"image: building {image_rel}")
    try:
        result = subprocess.run(
            argv,
            cwd=ROOT,
            capture_output=True,
            text=True,
            timeout=IMAGE_TIMEOUT,
            check=False,
        )
    except subprocess.TimeoutExpired:
        raise GateFailure(IMAGE, f"image build timed out after {IMAGE_TIMEOUT}s") from None
    if result.returncode != 0:
        tail = "\n".join((result.stdout + result.stderr).splitlines()[-20:])
        raise GateFailure(IMAGE, f"image build failed ({result.returncode}):\n{tail}")
    if not image.is_file():
        raise GateFailure(IMAGE, f"image missing after build: {image_rel}")


def host_record() -> dict:
    try:
        load1 = os.getloadavg()[0]
    except OSError:
        load1 = None
    try:
        qemu = subprocess.run(
            ["qemu-system-aarch64", "--version"],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        ).stdout.splitlines()[0]
    except (OSError, subprocess.TimeoutExpired, IndexError):
        qemu = "unavailable"
    return {
        "load1": round(load1, 2) if load1 is not None else None,
        "nproc": os.cpu_count(),
        "qemu": qemu,
    }


def write_sums(evidence: Path) -> None:
    lines = []
    for path in sorted(evidence.iterdir()):
        if path.is_file() and path.name != "SHA256SUMS":
            lines.append(f"{sha256_file(path)}  {path.name}")
    (evidence / "SHA256SUMS").write_text("\n".join(lines) + "\n", encoding="utf-8")


def send_command(serial: Serial, command: str, pattern: str, stage: str) -> int:
    """Send one command and wait for its output and the following prompt."""
    at = serial.mark()
    serial.send(command + "\n")
    serial.expect(pattern, STEP_TIMEOUT, stage, since=at)
    serial.expect(PROMPT, STEP_TIMEOUT, stage, since=at)
    return at


def run_probe(serial: Serial) -> tuple[int, int]:
    """Run the controlled probe and return its thread id and output offset."""
    at = serial.mark()
    serial.send("/bin/dtrace-probe\n")
    probe = serial.expect(PROBE_TID, PROBE_TIMEOUT, PROBE, since=at)
    tid = int(probe.group(1))
    if tid == 0:
        raise GateFailure(PROBE, "probe reported thread id zero")
    serial.expect(PROBE_DONE, PROBE_TIMEOUT, PROBE, since=at)
    serial.expect(PROMPT, STEP_TIMEOUT, PROBE, since=at)
    return tid, at


def run_flow(serial: Serial) -> dict:
    serial.expect(PROMPT, BOOT_TIMEOUT, BOOT)

    at = serial.mark()
    serial.send("dtrace -l\n")
    serial.expect(PROBE_LIST_ENTRY, STEP_TIMEOUT, LIST, since=at)
    serial.expect(PROBE_LIST_RETURN, STEP_TIMEOUT, LIST, since=at)
    serial.expect(PROMPT, STEP_TIMEOUT, LIST, since=at)

    # Empty the ring first, then trace both directions so the strace-style consumer can
    # pair each entry with its return record.
    send_command(serial, "dtrace -c", RINGS_CLEARED, ENABLE)
    send_command(serial, "dtrace -e 1", PROBE_ENABLED.format(probe=1), ENABLE)
    send_command(serial, "dtrace -e 2", PROBE_ENABLED.format(probe=2), ENABLE)

    tid, _ = run_probe(serial)
    command = f"dtrace -r 8 -t {tid}"
    records_at = serial.mark()
    serial.send(command + "\n")
    summary = re.compile(
        rf"^dtrace: target pid=0 tid={tid} read=[0-9]+ shown=8 dropped=[0-9]+\n",
        re.MULTILINE,
    )
    serial.expect(summary.pattern, STEP_TIMEOUT, SUMMARY, since=records_at)
    serial.expect(PROMPT, STEP_TIMEOUT, SUMMARY, since=records_at)
    segment = serial.text[records_at:]
    line = re.compile(STRACE_LINE.format(tid=tid), re.MULTILINE)
    entry_shown = len(line.findall(segment))
    if entry_shown != 8:
        raise GateFailure(RECORDS, f"expected 8 filtered records, saw {entry_shown}")
    if not re.search(THREAD_SELF_CALL.format(tid=tid), segment, re.MULTILINE):
        raise GateFailure(RECORDS, "no completed THREAD_SELF call for the probe thread")

    send_command(serial, "dtrace -d 1", PROBE_DISABLED.format(probe=1), ENABLE)
    send_command(serial, "dtrace -d 2", PROBE_DISABLED.format(probe=2), ENABLE)
    send_command(serial, "dtrace -c", RINGS_CLEARED, ENABLE)
    send_command(serial, "dtrace -e 1", PROBE_ENABLED.format(probe=1), ENABLE)
    send_command(serial, "dtrace -e 2", PROBE_ENABLED.format(probe=2), ENABLE)

    return_tid, _ = run_probe(serial)
    return_command = f"dtrace -r 128 -t {return_tid}"
    records_at = serial.mark()
    serial.send(return_command + "\n")
    return_summary = re.compile(
        rf"^dtrace: target pid=0 tid={return_tid} read=[0-9]+ shown=([0-9]+) dropped=[0-9]+\n",
        re.MULTILINE,
    )
    summary_match = serial.expect(
        return_summary.pattern, STEP_TIMEOUT, SUMMARY, since=records_at
    )
    serial.expect(PROMPT, STEP_TIMEOUT, SUMMARY, since=records_at)
    segment = serial.text[records_at:]
    printed = len(re.findall(STRACE_LINE.format(tid=return_tid), segment, re.MULTILINE))
    shown = int(summary_match.group(1))
    if printed != shown:
        raise GateFailure(
            RETURN, f"summary shown={shown} but {printed} record lines were printed"
        )
    if not re.search(THREAD_SELF_CALL.format(tid=return_tid), segment, re.MULTILINE):
        raise GateFailure(RETURN, "no successful return record with the thread id")
    if not re.search(FAILED_CALL.format(tid=return_tid), segment, re.MULTILINE):
        raise GateFailure(RETURN, "no return/errno record for the failing syscall")

    send_command(serial, "dtrace -s", RING_STATS, SUMMARY)

    serial.send("exit 0\n")
    serial.expect(GUEST_EXITED, GUEST_EXIT_TIMEOUT, GUEST_EXIT)
    return {
        "probe_tid": tid,
        "read_command": command,
        "filtered_records": entry_shown,
        "return_tid": return_tid,
        "return_command": return_command,
        "return_records": printed,
    }


def run(args: argparse.Namespace) -> int:
    if args.arch != "aarch64":
        log(f"unsupported arch `{args.arch}` (aarch64 is the gate cell)")
        return EXIT_STAGE[SETUP]
    code = Path(os.environ.get("RAVEN_AAVMF_CODE", DEFAULT_AAVMF_CODE))
    vars_src = Path(os.environ.get("RAVEN_AAVMF_VARS", DEFAULT_AAVMF_VARS))
    if not code.is_file() or not vars_src.is_file():
        log(f"AAVMF firmware missing: {code} / {vars_src}")
        return EXIT_STAGE[SETUP]
    if not shutil.which("qemu-system-aarch64"):
        log("qemu-system-aarch64 is required")
        return EXIT_STAGE[SETUP]

    evidence = Path(args.evidence_dir)
    evidence.mkdir(parents=True, exist_ok=True)
    work = ROOT / "build" / "dtrace-diag" / "aarch64"
    work.mkdir(parents=True, exist_ok=True)
    image = ROOT / IMAGE_REL
    serial_path = evidence / "aarch64-serial.log"
    qemu_log = evidence / "aarch64-qemu.log"
    summary_path = evidence / "aarch64-summary.json"
    serial_path.unlink(missing_ok=True)
    qemu_log.unlink(missing_ok=True)
    serial_path.touch()
    vars_path = work / "AAVMF_VARS.fd"
    shutil.copyfile(vars_src, vars_path)

    started = time.monotonic()
    started_utc = utc_now()
    failure: GateFailure | None = None
    flow: dict = {}
    image_built = False
    process = None
    serial = None
    try:
        if args.no_build:
            if not image.is_file():
                raise GateFailure(IMAGE, f"image missing: {IMAGE_REL}")
        elif not image.is_file() or args.force_build:
            build_image(image)
            image_built = True
        log(f"boot: accel=tcg image={IMAGE_REL}")
        with qemu_log.open("w", encoding="utf-8") as qemu_out:
            process = subprocess.Popen(
                qemu_argv(image, code, vars_path),
                cwd=ROOT,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=qemu_out,
            )
            serial = Serial(process, TOTAL_TIMEOUT)
            flow = run_flow(serial)
    except GateFailure as error:
        failure = error
    finally:
        if process is not None:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
        vars_path.unlink(missing_ok=True)

    serial_bytes = b""
    if serial is not None:
        serial._drain(0.0)
        serial_bytes = bytes(serial.raw)
    serial_path.write_bytes(serial_bytes)

    elapsed = round(time.monotonic() - started, 1)
    record = {
        "ticket": "S801",
        "arch": args.arch,
        "accel": "tcg",
        "started_utc": started_utc,
        "elapsed_seconds": elapsed,
        "commit": git_head(),
        "image": str(IMAGE_REL),
        "image_built": image_built,
        "image_sha256": sha256_file(image) if image.is_file() else None,
        "operator_commands": OPERATOR_COMMANDS,
        "probe_tid": flow.get("probe_tid"),
        "read_command": flow.get("read_command"),
        "filtered_records": flow.get("filtered_records"),
        "return_tid": flow.get("return_tid"),
        "return_command": flow.get("return_command"),
        "return_records": flow.get("return_records"),
        "serial": serial_path.name,
        "serial_bytes": len(serial_bytes),
        "serial_sha256": sha256_file(serial_path),
        "failure_stage": failure.stage if failure else None,
        "failure_detail": failure.detail if failure else None,
        "passed": failure is None,
        "qemu_exit": process.returncode if process is not None else None,
        "host": host_record(),
    }
    summary_path.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
    write_sums(evidence)

    if failure is None:
        log(
            f"PASS tid={flow.get('probe_tid')} records={flow.get('filtered_records')} "
            f"return_tid={flow.get('return_tid')} "
            f"return_records={flow.get('return_records')} "
            f"elapsed={elapsed}s serial={serial_path.name}"
        )
        return 0
    tail = strip_ansi(serial_bytes).splitlines()[-20:]
    for line in tail:
        print(f"serial: {line}")
    log(f"FAIL stage={failure.stage} detail={failure.detail} elapsed={elapsed}s")
    return EXIT_STAGE[failure.stage]


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(prog="dtrace-diag-aarch64-gate")
    parser.add_argument("--arch", default="aarch64", choices=("aarch64",))
    parser.add_argument("--accel", default="tcg", choices=("tcg",))
    parser.add_argument("--evidence-dir", default=None)
    parser.add_argument("--no-build", action="store_true")
    parser.add_argument("--force-build", action="store_true")
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    if args.evidence_dir is None:
        try:
            args.evidence_dir = str(default_evidence_dir())
        except GateFailure as error:
            log(f"FAIL stage={error.stage} detail={error.detail}")
            return EXIT_STAGE[error.stage]
    try:
        return run(args)
    except GateFailure as error:
        log(f"FAIL stage={error.stage} detail={error.detail}")
        return EXIT_STAGE[error.stage]


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
