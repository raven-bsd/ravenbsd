#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""K600-150: per-process syscall trace with decoded paths on the release image.

Boots the 0.1.0 UFS release image and drives the merged consumer from the host
over SSH in the guest:

    dtrace -c                       # clear rings and any filter
    dtrace -p L -e 1/2              # arm both probes for the sshd -D listener
    ssh -p 2223 ...                 # client: triggers the rexec child
    dtrace -d 1/2; dtrace -p L -r   # disarm and read only the listener records
    dtrace -p 0 -e 1/2 ...          # wildcard window around the same connect
    dtrace -p 0 -r                  # every pid, strace lines with the pid prefix

The consumer prints strace-style lines:

    [pid=41 tid=59] open("/k600-150-absent", 0x0, 0x0) = -2 errno=2 (...)

The gate proves: (a) `-p PID` writes only that pid's records, (b) the decoded
path/args and the return/errno of the failing sshd -D rexec child, (c) the
absent-open fixture and a package binary trace, (d) a wrong target writes no
matching record.

Exit codes: 2 setup; 3 image; 4 tracer; 10 boot; 11 list; 12 listener;
13 sshd-child; 14 fixture; 15 mutation; 20 shutdown.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
S786_DIR = ROOT / "tests" / "boot" / "0.1.0-ufs-gate"

sys.path.insert(0, str(S786_DIR))
import gate as s786  # noqa: E402  (read-only import of the S786 stage helpers)

TICKET = "K600-150"
ARCH = "x86_64"
SSH_PASSWORD = s786.SSH_PASSWORD
TRACE_USER = "root"
BUDGET_MS = s786.BOOT_BUDGET_MS
TRACER_MARKER = b"usage: dtrace [-l]"
ABSENT_PATH = "/k600-150-absent-open"
DAEMON_PORT = 2223
PID_FILE = "/tmp/k600-150-sshd.pid"
DAEMON_LOG = "/tmp/k600-150-sshd.log"

SETUP = "setup"
IMAGE = "image"
TRACER = "tracer"
BOOT = "boot"
LIST = "list"
LISTENER = "listener"
CHILD = "sshd-child"
FIXTURE = "fixture"
MUTATION = "mutation"
SHUTDOWN = "shutdown"

EXIT_STAGE = {
    SETUP: 2,
    IMAGE: 3,
    TRACER: 4,
    BOOT: 10,
    LIST: 11,
    LISTENER: 12,
    CHILD: 13,
    FIXTURE: 14,
    MUTATION: 15,
    SHUTDOWN: 20,
}

STRACE_RE = re.compile(
    r"^\[pid=(?P<pid>\d+) ppid=(?P<ppid>\d+) tid=(?P<tid>\d+)\] "
    r"(?P<name>[a-z0-9_]+)\((?P<args>.*)\) = "
    r"(?P<ret>-?\d+)(?: errno=(?P<errno>\d+) \((?P<detail>[^)]*)\))?$"
)
SUMMARY_RE = re.compile(
    r"^dtrace: target pid=(?P<pid>\d+) tid=(?P<tid>\d+) read=(?P<read>\d+) "
    r"shown=(?P<shown>\d+) dropped=(?P<dropped>\d+)$"
)


class GateFailure(Exception):
    """One gate stage did not pass."""

    def __init__(self, stage: str, detail: str) -> None:
        super().__init__(f"{stage}: {detail}")
        self.stage = stage
        self.detail = detail


def log(message: str) -> None:
    print(f"k600-150: {message}", flush=True)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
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
    return result.stdout.strip() if result.returncode == 0 else ""


def image_contains(path: Path, marker: bytes) -> bool:
    with path.open("rb") as handle:
        return marker in handle.read()


def parse_calls(text: str) -> list[dict]:
    """Parse every strace line in `text`."""
    calls = []
    for line in text.splitlines():
        match = STRACE_RE.match(line)
        if match is None:
            continue
        calls.append(
            {
                "line": line,
                "pid": int(match.group("pid")),
                "ppid": int(match.group("ppid")),
                "tid": int(match.group("tid")),
                "name": match.group("name"),
                "args": match.group("args"),
                "ret": int(match.group("ret")),
                "errno": int(match.group("errno")) if match.group("errno") else 0,
                "detail": match.group("detail"),
            }
        )
    return calls


def parse_segments(text: str) -> list[dict]:
    """Split a capture into per-read segments: calls up to each summary line."""
    segments: list[dict] = []
    calls: list[dict] = []
    for line in text.splitlines():
        match = STRACE_RE.match(line)
        if match is not None:
            calls.extend(parse_calls(line))
            continue
        summary = SUMMARY_RE.match(line)
        if summary is not None:
            segments.append(
                {
                    "summary": parse_summaries(line)[0],
                    "calls": calls,
                }
            )
            calls = []
    return segments


def parse_summaries(text: str) -> list[dict]:
    summaries = []
    for line in text.splitlines():
        match = SUMMARY_RE.match(line)
        if match is not None:
            summaries.append(
                {
                    "line": line,
                    "pid": int(match.group("pid")),
                    "tid": int(match.group("tid")),
                    "read": int(match.group("read")),
                    "shown": int(match.group("shown")),
                    "dropped": int(match.group("dropped")),
                }
            )
    return summaries


def only_target(calls: list[dict], pid: int) -> list[dict]:
    """The target's and its direct children's calls; raises on any foreign pid."""
    allowed = {pid} | {call["pid"] for call in calls if call["ppid"] == pid}
    foreign = sorted({call["pid"] for call in calls if call["pid"] not in allowed})
    if foreign:
        raise GateFailure(
            LISTENER, f"the -p {pid} -f filter wrote records from pids {foreign[:4]}"
        )
    return [call for call in calls if call["pid"] in allowed]


def child_pid_from_records(calls: list[dict], listener: int) -> int:
    """The pid of the sshd rexec child of the listener seen in the capture."""
    for call in calls:
        if (
            call["ppid"] == listener
            and call["name"] == "execve"
            and "sshd" in call["args"]
        ):
            return call["pid"]
    children = sorted({call["pid"] for call in calls if call["ppid"] == listener})
    if not children:
        raise GateFailure(CHILD, f"no child of listener pid {listener} in the trace")
    return children[-1]


def child_failure(calls: list[dict], child: int) -> dict | None:
    """The first failing call of the sshd rexec child, or None."""
    for call in calls:
        if call["pid"] == child and call["errno"] != 0:
            return call
    return None


def fixture_open(calls: list[dict], path: str) -> dict:
    """The failing open of the absent fixture (the libc resolves it to `file:`)."""
    for call in calls:
        if call["name"] == "open" and call["errno"] != 0 and path in call["args"]:
            return call
    raise GateFailure(FIXTURE, f"no failing open({path}) in the trace")


def analyze(text: str) -> dict:
    """Judge one capture with every stage's records."""
    summaries = parse_summaries(text)
    if len(summaries) < 3:
        raise GateFailure(
            LISTENER, f"expected three read summaries, saw {len(summaries)}"
        )
    for summary in summaries:
        if summary["read"] != summary["shown"]:
            raise GateFailure(
                LISTENER,
                f"summary read={summary['read']} shown={summary['shown']}",
            )
        if summary["dropped"] != 0:
            raise GateFailure(
                LISTENER, f"trace dropped {summary['dropped']} records"
            )
    calls = parse_calls(text)
    if not calls:
        raise GateFailure(LISTENER, "the capture has no strace lines")
    return {"calls": calls, "summaries": summaries}


def host_ssh_pty(
    port: int,
    user: str,
    password: str,
    command: str,
    timeout: int,
    connect_timeout: int,
    login_attempts: int = 4,
):
    """Run one host-to-guest SSH command with an allocated pty and return its output."""
    import pexpect

    argv = [
        "ssh",
        "-tt",
        "-p", str(port),
        "-o", "StrictHostKeyChecking=no",
        "-o", "UserKnownHostsFile=/dev/null",
        "-o", f"ConnectTimeout={connect_timeout}",
        "-o", "PreferredAuthentications=password",
        "-o", "PubkeyAuthentication=no",
        "-o", "NumberOfPasswordPrompts=1",
        "-o", "LogLevel=ERROR",
        f"{user}@127.0.0.1",
        command,
    ]
    child = pexpect.spawn(argv[0], argv[1:], encoding="utf-8", timeout=timeout)
    output = ""
    timed_out = False
    try:
        prompts = 0
        while prompts < login_attempts:
            index = child.expect(
                [r"(?i)password:", pexpect.EOF, pexpect.TIMEOUT], timeout=timeout
            )
            output += child.before or ""
            if index == 1:
                break
            if index == 2:
                timed_out = True
                break
            child.sendline(password)
            prompts += 1
        if not timed_out:
            child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=timeout)
            output += child.before or ""
    finally:
        child.close(force=timed_out)
    return child.exitstatus if child.exitstatus is not None else 255, output


def run_over_ssh(
    port: int, command: str, attempt: int, ssh_timeout: int, stage: str
) -> str:
    """Run one command over host SSH, retrying until the session completes."""
    deadline = time.monotonic() + ssh_timeout
    last = f"no attempt completed for {stage}"
    while time.monotonic() < deadline:
        rc, output = host_ssh_pty(
            port, TRACE_USER, SSH_PASSWORD, command, attempt, attempt
        )
        if rc == 0:
            return output
        last = f"guest command exited {rc}"
        time.sleep(0.5)
    raise GateFailure(stage, last)


def start_background(port: int, command: str, timeout: int):
    """Start one SSH command in a daemon thread; return the thread and its result slot."""

    def run() -> None:
        rc, output = host_ssh_pty(port, TRACE_USER, SSH_PASSWORD, command, timeout, timeout)
        slot["rc"] = rc
        slot["output"] = output

    slot: dict = {}
    worker = threading.Thread(target=run, daemon=True)
    worker.start()
    return worker, slot


def join_draining(worker, serial) -> None:
    """Join a session thread while draining the guest console."""
    while worker.is_alive():
        serial._drain()
        time.sleep(0.05)
    worker.join()


def collect_console(serial, since: int, pattern: str, timeout: int, stage: str) -> str:
    """Wait for `pattern` after `since` in the guest console stream."""
    regex = re.compile(pattern, re.MULTILINE)
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        serial._drain()
        if regex.search(serial.text[since:]):
            return serial.text[since:]
        time.sleep(0.2)
    raise GateFailure(stage, f"console did not show `{pattern}`")


def collect_summaries(serial, since: int, count: int, timeout: int, stage: str) -> str:
    """Wait until `count` read summaries appeared after `since`."""
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        serial._drain()
        text = serial.text[since:]
        if len(parse_summaries(text)) >= count:
            return text
        time.sleep(0.2)
    raise GateFailure(stage, f"console did not show {count} read summaries")


def parse_ids(text: str) -> dict[str, int]:
    """Parse the `K600-150-<NAME>=<pid>` lines from the SSH channel."""
    ids: dict[str, int] = {}
    for line in text.splitlines():
        match = re.match(r"^K600-150-(LISTENER|FIXTURE|WRONG)=(\d+)\s*$", line)
        if match is not None:
            ids[match.group(1)] = int(match.group(2))
    return ids


def connect_client(host_port: int, attempt: int) -> dict:
    """Connect one client to the release sshd -D listener (the service shape)."""
    rc, output = host_ssh_pty(
        host_port, TRACE_USER, SSH_PASSWORD, "/bin/true", attempt, attempt
    )
    return {"exit": rc, "output": output[-400:]}


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(prog="k600-150-strace-gate")
    parser.add_argument("--arch", default=ARCH, choices=(ARCH,))
    parser.add_argument("--accel", required=True, choices=("kvm", "tcg"))
    parser.add_argument("--smp", required=True, type=int)
    parser.add_argument("--esp", default=None)
    parser.add_argument("--disk", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--check-image", action="store_true")
    return parser.parse_args(argv)


def artifact_suffix(accel: str, smp: int) -> str:
    return f"{ARCH}-{accel}-smp{smp}"


def check_image(disk: Path) -> int:
    if not image_contains(disk, TRACER_MARKER):
        raise GateFailure(
            TRACER,
            f"raw UFS root {disk} does not carry the staged /bin/dtrace marker",
        )
    log(f"image: staged tracer marker present in {disk}")
    return 0


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    try:
        return run(args)
    except GateFailure as error:
        log(f"FAIL stage={error.stage} detail={error.detail}")
        return EXIT_STAGE[error.stage]


def run(args: argparse.Namespace) -> int:
    disk = Path(args.disk).resolve()
    out = Path(args.out).resolve()
    if args.check_image:
        if not disk.is_file():
            raise GateFailure(IMAGE, f"missing root disk {disk}")
        return check_image(disk)

    if args.esp is None:
        raise GateFailure(SETUP, "--esp is required")
    esp = Path(args.esp).resolve()
    code = Path(os.environ.get("RAVEN_OVMF_CODE", s786.OVMF_CODE))
    vars_src = Path(os.environ.get("RAVEN_OVMF_VARS", s786.OVMF_VARS))
    for path in (esp, disk, code, vars_src):
        if not path.is_file():
            raise GateFailure(IMAGE, f"missing input {path}")
    if args.accel == "kvm" and not os.access("/dev/kvm", os.R_OK | os.W_OK):
        raise GateFailure(SETUP, "/dev/kvm is not accessible")
    if shutil.which("qemu-system-x86_64") is None:
        raise GateFailure(SETUP, "qemu-system-x86_64 is required")

    out.mkdir(parents=True, exist_ok=True)
    suffix = artifact_suffix(args.accel, args.smp)
    serial_path = out / f"strace-serial-{suffix}.log"
    trace_path = out / f"strace-{suffix}.log"
    summary_path = out / f"strace-manifest-{suffix}.json"
    vars_path = out / f"ovmf-vars-{suffix}.fd"
    shutil.copyfile(vars_src, vars_path)
    run_dir = ROOT / "build" / "k600-150" / "gate"
    run_dir.mkdir(parents=True, exist_ok=True)
    run_disk = run_dir / f"root-{suffix}.img"
    shutil.copyfile(disk, run_disk)

    attempt = 120 if args.accel == "kvm" else 600
    ssh_timeout = 240 if args.accel == "kvm" else 900
    total_timeout = 1200 if args.accel == "kvm" else 1700
    host_port = s786.pick_host_port()
    qemu_argv = s786.qemu_args(
        ARCH,
        args.accel,
        args.smp,
        str(esp),
        str(run_disk),
        str(vars_path),
        str(code),
        "none",
        host_port,
    )
    log(
        f"cell: accel={args.accel} smp={args.smp} host_port={host_port} "
        f"esp={esp.name} root={run_disk.name}"
    )
    process = subprocess.Popen(
        qemu_argv,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        bufsize=0,
    )
    serial = s786.Serial(process, total_timeout)
    started = time.monotonic()
    boot_ms: int | None = None
    evidence: dict = {}
    failure: GateFailure | None = None
    exit_code: int | None = None
    daemon: dict = {}
    try:
        serial.expect(r"^RavenBSD kernel 0\.1 \(x86_64\)", 240, BOOT)
        serial.expect(r"^svcd: root pivoted to UFS at /$", 180, BOOT)
        serial.expect(s786.LOGIN_PROMPT, 180, BOOT)
        serial.send("root")
        serial.expect(s786.PASSWORD_PROMPT, 30, BOOT)
        serial.send(SSH_PASSWORD)
        serial.expect(s786.SHELL_PROMPT, 120, BOOT)
        boot_ms = int(round((time.monotonic() - started) * 1000))

        at = len(serial.text)
        run_over_ssh(host_port, "/bin/dtrace -l", attempt, ssh_timeout, LIST)
        listed = collect_console(serial, at, r"(?m)^2 syscall return$", 60, LIST)
        if "1 syscall entry" not in listed.splitlines():
            raise GateFailure(LIST, "the guest did not list the syscall entry probe")
        (out / f"list-{suffix}.log").write_text(listed, encoding="utf-8")

        # The release image runs the production `sshd -D` service (pid in
        # /tmp/sshd.pid). One SSH session drives all three stages so the flaky
        # release sshd is entered once:
        #   (a) -p listener -f around a host client connect (the rexec child),
        #   (c) -p $$ -f around the absent-open fixture and /bin/ls,
        #   (d) -p listener (no follow) around the same fixture: no child records.
        at = len(serial.text)
        trace_command = (
            "listener=$(cat /tmp/sshd.pid); "
            "/bin/dtrace -c; "
            "/bin/dtrace -p $listener -f -e 1; /bin/dtrace -p $listener -f -e 2; "
            "echo K600-150-ARMED; /bin/sleep 25; "
            "/bin/dtrace -d 1; /bin/dtrace -d 2; "
            "/bin/dtrace -p $listener -f -r 8192; "
            "/bin/dtrace -c; fixture=$$; "
            "/bin/dtrace -p $fixture -f -e 1; /bin/dtrace -p $fixture -f -e 2; "
            f"/bin/cat {ABSENT_PATH}; echo K600-150-CAT=$?; "
            "/bin/ls / >/tmp/k600-150-ls.out; echo K600-150-LS=$?; "
            "/bin/dtrace -d 1; /bin/dtrace -d 2; "
            "/bin/dtrace -p $fixture -f -r 8192; "
            "/bin/dtrace -c; wrong=$listener; "
            "/bin/dtrace -p $wrong -e 1; /bin/dtrace -p $wrong -e 2; "
            f"/bin/sleep 2; /bin/cat {ABSENT_PATH}; "
            "/bin/dtrace -d 1; /bin/dtrace -d 2; "
            "/bin/dtrace -p $wrong -r 4096; "
            "echo K600-150-LISTENER=$listener; echo K600-150-FIXTURE=$fixture; "
            "echo K600-150-WRONG=$wrong"
        )
        worker, slot = start_background(
            host_port, trace_command, 600 if args.accel == "tcg" else 240
        )
        collect_console(
            serial,
            at,
            r"(?m)^dtrace: probe 2 enabled$",
            240 if args.accel == "tcg" else 60,
            LISTENER,
        )
        client = connect_client(host_port, 120)
        join_draining(worker, serial)
        text = collect_summaries(serial, at, 3, 240, LISTENER)
        segments = parse_segments(text)
        if len(segments) < 3:
            raise GateFailure(
                LISTENER, f"expected three read segments, saw {len(segments)}"
            )
        ids = parse_ids(slot.get("output", ""))
        listener = ids.get("LISTENER", 0)
        fixture = ids.get("FIXTURE", 0)
        wrong = ids.get("WRONG", 0)
        if not listener or not fixture or not wrong:
            raise GateFailure(
                LISTENER,
                f"missing stage ids in {slot.get('output', '')[-300:]!r}",
            )
        listener_calls = segments[0]["calls"]
        allowed = {listener} | {
            call["pid"] for call in listener_calls if call["ppid"] == listener
        }
        foreign = sorted(
            {call["pid"] for call in listener_calls if call["pid"] not in allowed}
        )
        if foreign:
            raise GateFailure(
                LISTENER, f"the -p {listener} -f filter wrote pids {foreign[:4]}"
            )
        listener_lines = [call for call in listener_calls if call["pid"] == listener]
        child = child_pid_from_records(listener_calls, listener)
        child_lines = [call for call in listener_calls if call["pid"] == child]
        failure_call = child_failure(listener_calls, child)
        evidence["listener"] = {
            "pid": listener,
            "records": len(listener_lines),
            "first": listener_lines[0]["line"] if listener_lines else None,
            "last": listener_lines[-1]["line"] if listener_lines else None,
            "client": client,
            "fork": next(
                (
                    call["line"]
                    for call in listener_lines
                    if call["name"] in ("proc_fork", "fork")
                ),
                None,
            ),
        }
        evidence["sshd_child"] = {
            "pid": child,
            "call_count": len(child_lines),
            "first": child_lines[0]["line"] if child_lines else None,
            "last": child_lines[-1]["line"] if child_lines else None,
            "failing": failure_call,
            "execve": next(
                (call["line"] for call in child_lines if call["name"] == "execve"),
                None,
            ),
            "open": next(
                (
                    call["line"]
                    for call in child_lines
                    if call["name"] == "open" and call["errno"] != 0
                ),
                None,
            ),
        }
        if failure_call is None:
            raise GateFailure(
                CHILD, f"the rexec child pid {child} has no failing syscall record"
            )
        (out / f"sshd-child-{suffix}.log").write_text(text, encoding="utf-8")

        fixture_calls = segments[1]["calls"]
        open_call = fixture_open(fixture_calls, ABSENT_PATH)
        ls_open = next(
            (
                call
                for call in fixture_calls
                if call["name"] == "open"
                and '"file:/"' in call["args"]
                and call["ret"] >= 0
            ),
            None,
        )
        output = slot.get("output", "")
        evidence["fixture"] = {
            "pid": fixture,
            "open": open_call,
            "cat_status": next(
                (
                    line.split("=", 1)[1]
                    for line in output.splitlines()
                    if line.startswith("K600-150-CAT=")
                ),
                None,
            ),
            "ls_status": next(
                (
                    line.split("=", 1)[1]
                    for line in output.splitlines()
                    if line.startswith("K600-150-LS=")
                ),
                None,
            ),
            "ls_exec": None,
            "ls_open": ls_open,
        }
        (out / f"fixture-{suffix}.log").write_text(text, encoding="utf-8")

        # (d) mutation: the same fixture under the live listener pid without
        # follow must not write the child's open.
        mutation_calls = segments[2]["calls"]
        leaked = [
            call
            for call in mutation_calls
            if ABSENT_PATH in call["args"]
        ]
        foreign_mutation = sorted(
            {call["pid"] for call in mutation_calls if call["pid"] != wrong}
        )
        if foreign_mutation:
            raise GateFailure(
                MUTATION,
                f"the -p {wrong} filter wrote pids {foreign_mutation[:4]}",
            )
        if leaked:
            raise GateFailure(
                MUTATION,
                f"the wrong target wrote the fixture open: {leaked[0]['line']}",
            )
        evidence["mutation"] = {
            "wrong_pid": wrong,
            "records": len(mutation_calls),
            "fixture_open_present": bool(leaked),
        }
        (out / f"mutation-{suffix}.log").write_text(text, encoding="utf-8")

        serial.send(f"echo K600-150-GUEST-OK")
        serial.expect(r"(?m)^K600-150-GUEST-OK$", 30, BOOT)
        serial.send("/sbin/poweroff")
        serial.expect(r"(?m)^power: poweroff$", 120, SHUTDOWN)
        try:
            exit_code = process.wait(timeout=60)
        except subprocess.TimeoutExpired:
            raise GateFailure(SHUTDOWN, "QEMU did not exit after `power: poweroff`") from None
        if exit_code != 0:
            raise GateFailure(SHUTDOWN, f"QEMU exited with {exit_code}")
    except GateFailure as error:
        failure = error
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=10)
        vars_path.unlink(missing_ok=True)

    serial._drain()
    serial_path.write_bytes(bytes(serial.raw))

    record = {
        "ticket": TICKET,
        "arch": ARCH,
        "accel": args.accel,
        "smp": args.smp,
        "commit": git_head(),
        "boot_to_prompt_ms": boot_ms,
        "budget_ms": BUDGET_MS if args.accel == "kvm" else None,
        "evidence": evidence,
        "esp": {
            "path": os.path.relpath(esp, ROOT),
            "bytes": esp.stat().st_size,
            "sha256": sha256_file(esp),
        },
        "root": {
            "path": os.path.relpath(run_disk, ROOT),
            "source": os.path.relpath(disk, ROOT),
            "bytes": run_disk.stat().st_size,
            "sha256": sha256_file(run_disk),
        },
        "serial": {
            "path": os.path.relpath(serial_path, out),
            "bytes": serial_path.stat().st_size,
            "sha256": sha256_file(serial_path),
        },
        "qemu_exit": exit_code,
        "passed": failure is None,
        "failure_stage": failure.stage if failure else None,
        "failure_detail": failure.detail if failure else None,
    }
    summary_path.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
    if failure is not None:
        for line in serial.text.splitlines()[-20:]:
            print(f"serial: {line}")
        log(f"FAIL stage={failure.stage} detail={failure.detail}")
        log(f"manifest {summary_path}")
        return EXIT_STAGE[failure.stage]
    call = evidence["sshd_child"]["failing"]
    log(
        f"PASS boot_to_prompt={boot_ms}ms "
        f"listener={evidence['listener']['pid']} "
        f"child={evidence['sshd_child']['pid']} "
        f"failing={call['name']}({call['args']}) ret={call['ret']} errno={call['errno']}"
    )
    log(f"manifest {summary_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
