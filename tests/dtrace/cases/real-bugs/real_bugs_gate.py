#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""K600-151: DTrace traces of the real package and sshd failures.

Boots the 0.1.0 UFS release image, stages one built pool binary from the K600
package pool into a private copy of the writable UFS root, arms the per-process
syscall provider against the login shell with ``-f`` (the direct-child follow
that K600-150 added), runs the documented failing operation, and captures the
decoded syscall/path/args/return/errno lines plus the target's own stdout,
stderr and exit status.

The five targets are the ticket's real failures:

* ``sshd-d``  - ``sshd -D -p 2223``: listener, rexec child and an in-guest client.
* ``perl``    - ``printf "%.3f\n", 5.006``: the ``frexp`` panic.
* ``zsh``     - an autoloaded function library: the ``getfpfunc`` failure.
* ``netcat``  - ``nc -w 3 127.0.0.1 22``: the historical ``asprintf`` failure.
* ``gawk``    - field/numeric arithmetic: the wrong value.

Exit codes: 0 pass (the target ran and its behaviour and calls were captured);
2 setup; 3 image; 4 stage; 10 boot; 11 trace; 12 target; 20 shutdown.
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
import time
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parents[4]
DT_DIR = ROOT / "tests" / "dtrace"
S786_DIR = ROOT / "tests" / "boot" / "0.1.0-ufs-gate"
sys.path.insert(0, str(DT_DIR))
sys.path.insert(0, str(S786_DIR))
import gate as s786  # noqa: E402  (read-only S786 QEMU/serial helpers)
import strace_gate as sg  # noqa: E402  (read-only K600-150 record parser)

TICKET = "K600-151"
ARCH = "x86_64"
UFS_OFFSET = 34 * 512
UFS_SIZE = 268435456
PASSWORD = s786.SSH_PASSWORD
UFS_INJECT = ROOT / "target" / "debug" / "ufs-inject"
POOL = Path(
    os.environ.get("RAVEN_PACKAGE_POOL", "/media/bo/Rustworx/work/k600-build/x86_64")
)
FIXTURES = ROOT / "tests" / "dtrace" / "fixtures" / "real-bugs"
OUT_FILE = "/tmp/k600-151.out"
ERR_FILE = "/tmp/k600-151.err"
PID_FILE = "/tmp/k600-151.pid"
STATUS_FILE = "/tmp/k600-151.status"

SETUP = "setup"
IMAGE = "image"
STAGE = "stage"
BOOT = "boot"
TRACE = "trace"
TARGET = "target"
SHUTDOWN = "shutdown"
EXIT_STAGE = {
    SETUP: 2,
    IMAGE: 3,
    STAGE: 4,
    BOOT: 10,
    TRACE: 11,
    TARGET: 12,
    SHUTDOWN: 20,
}


class GateFailure(Exception):
    """One stage of the gate did not pass."""

    def __init__(self, stage: str, detail: str) -> None:
        super().__init__(f"{stage}: {detail}")
        self.stage = stage
        self.detail = detail


def log(message: str) -> None:
    print(f"k600-151: {message}", flush=True)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def git_head() -> str:
    try:
        result = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return ""
    return result.stdout.strip() if result.returncode == 0 else ""


def records(text: str) -> list[dict]:
    """Every decoded strace call in `text`."""
    return sg.parse_calls(text)


def find_spawned_pid(calls: list[dict], guest: str) -> int:
    """The pid of the process spawned to run the staged binary.

    The follow trace records the shell's spawn open of the staged path
    (`open("file:<guest>")`), then the child process's own calls. The libc
    `execve` is spawn plus an FdMap, so the child has no `execve` record; the
    first call whose `ppid` is the opener after that open is the target.
    """
    prefix = f'"file:{guest}'
    for index, call in enumerate(calls):
        if call["name"] != "open" or not call["args"].startswith(prefix):
            continue
        opener = call["pid"]
        for later in calls[index + 1 :]:
            if later["pid"] != opener and later["ppid"] == opener:
                return later["pid"]
        raise GateFailure(TARGET, f"no child of the opener pid {opener}")
    raise GateFailure(TARGET, f"no loader open of {guest} in the trace")


def pid_calls(calls: list[dict], pid: int) -> list[dict]:
    return [call for call in calls if call["pid"] == pid]


def first_failure(calls: list[dict]) -> dict | None:
    for call in calls:
        if call["errno"] != 0:
            return call
    return None


def path_calls(calls: list[dict], needle: str) -> list[dict]:
    """The path-decoded calls that name `needle`."""
    return [
        call
        for call in calls
        if needle in call["args"]
        and call["name"] in ("open", "chroot", "execve")
    ]


def find_path_pid(calls: list[dict], needle: str) -> int:
    """The pid of the first path-decoded call naming `needle`."""
    found = path_calls(calls, needle)
    if not found:
        raise GateFailure(TARGET, f"no path-decoded call for {needle}")
    return found[0]["pid"]


def find_writer_pid(calls: list[dict], text: str) -> int:
    """The pid that wrote exactly `text` to a descriptor in one call."""
    length = len(text.encode())
    if length == 0:
        raise GateFailure(TARGET, "empty output cannot identify the writer")
    for call in calls:
        if call["name"] == "write" and call["ret"] == length:
            return call["pid"]
    raise GateFailure(TARGET, f"no {length}-byte write in the trace")


def follow_pid(
    spec: PackageCase, calls: list[dict], stdout: str, stderr: str
) -> int:
    """The target pid in a follow trace."""
    if spec.needle:
        return find_path_pid(calls, spec.needle)
    for text in (stderr, stdout):
        if text:
            try:
                return find_writer_pid(calls, text)
            except GateFailure:
                continue
    return find_spawned_pid(calls, spec.guest)


def marker_value(text: str, marker: str) -> int | None:
    match = re.search(rf"(?m)^{re.escape(marker)}=(\d+)$", text)
    return int(match.group(1)) if match is not None else None


def between(text: str, start: str, end: str) -> str:
    """The bytes after `start` and before the next `end`; empty when absent."""
    match = re.search(start, text, re.MULTILINE)
    if match is None:
        return ""
    tail = text[match.end() :]
    stop = re.search(end, tail, re.MULTILINE)
    return tail[: stop.start()] if stop is not None else tail


@dataclass(frozen=True)
class PackageCase:
    """One built-pool target and its documented failing operation."""

    name: str
    pool: str
    guest: str
    failure: str
    stdout: str = ""
    stderr: str = ""
    exit: int = 0
    needle: str = ""
    extra: tuple[tuple[str, str], ...] = field(default=())


PACKAGE_CASES = {
    "perl": PackageCase(
        name="perl",
        pool="perl/dest/usr/bin/perl",
        guest="/opt/k600/perl/perl",
        failure=(
            "-e 'open(F, q{>}, q{/tmp/k600-151.pid}); print F $$; close F; "
            "select(undef,undef,undef,10); printf qq{%.3f\\n}, 5.006'"
        ),
        stderr="panic: frexp: *float*",
        exit=255,
    ),
    "zsh": PackageCase(
        name="zsh",
        pool="zsh/dest/usr/bin/zsh",
        guest="/opt/k600/zsh/zsh",
        failure="-f /opt/k600/zsh/function.zsh",
        stdout="zsh-fn-not-loaded",
        stderr="function definition file not found",
        exit=1,
        needle="/opt/k600/zsh/functions.zwc",
        extra=(
            (str(POOL / "ncurses/dest/usr/lib/libtinfo.so.6"), "/lib/libtinfo.so.6"),
            (str(FIXTURES / "zsh-functions" / "is-at-least"), "/opt/k600/zsh/functions/is-at-least"),
            (str(FIXTURES / "zsh-function.zsh"), "/opt/k600/zsh/function.zsh"),
        ),
    ),
    "gawk": PackageCase(
        name="gawk",
        pool="gawk/dest/usr/bin/gawk",
        guest="/opt/k600/gawk/gawk",
        failure=(
            "'BEGIN { system(\"/bin/sleep 10\"); total = 0 } "
            "$2 > 1 { total += $2 } END { print total, 6 * 7 }' "
            "/opt/k600/gawk/input.txt"
        ),
        stdout="0 0",
        exit=0,
        needle="/opt/k600/gawk/input.txt",
        extra=((str(FIXTURES / "gawk-column.txt"), "/opt/k600/gawk/input.txt"),),
    ),
    "netcat": PackageCase(
        name="netcat",
        pool="netcat-openbsd/dest/usr/bin/nc",
        guest="/opt/k600/netcat/nc",
        failure="-w 3 127.0.0.1 22",
        stdout="SSH-2.0",
        exit=0,
    ),
}


def judge_package(
    spec: PackageCase,
    calls: list[dict],
    pid: int,
    stdout: str,
    stderr: str,
    status: int,
) -> dict:
    """Judge one package run against its documented failure."""
    own = pid_calls(calls, pid)
    if not own:
        raise GateFailure(
            TARGET, f"pid {pid} produced no records after the filter was armed"
        )
    if status != spec.exit:
        raise GateFailure(
            TARGET, f"{spec.name} exit={status} expected {spec.exit}"
        )
    if spec.stdout and spec.stdout not in stdout:
        raise GateFailure(
            TARGET, f"{spec.name} stdout={stdout!r} lacks {spec.stdout!r}"
        )
    if spec.stderr and spec.stderr not in stderr:
        raise GateFailure(
            TARGET, f"{spec.name} stderr={stderr!r} lacks {spec.stderr!r}"
        )
    if spec.needle:
        paths = path_calls(own, spec.needle)
        if not paths:
            raise GateFailure(
                TARGET, f"no path-decoded call for {spec.needle} in pid {pid}"
            )
    else:
        paths = []
    first_errno = first_failure(own)
    failing = None
    if paths:
        failing = next((call for call in paths if call["errno"] != 0), None)
    if failing is None:
        failing = first_errno
    return {
        "pid": pid,
        "calls": len(own),
        "failing": failing,
        "first_errno": first_errno,
        "paths": paths,
        "exit_reproduced": status == spec.exit,
        "last": [call["line"] for call in own[-6:]],
    }


def judge_netcat(
    calls: list[dict],
    pid: int,
    stdout: str,
    stderr: str,
    status: int,
) -> dict:
    """Judge the nc loopback row: the banner, or the exact asprintf failure."""
    own = pid_calls(calls, pid)
    if not own:
        raise GateFailure(TARGET, f"pid {pid} produced no call records")
    failing = first_failure(own)
    if stdout.startswith("SSH-2.0") and status == 0:
        return {
            "pid": pid,
            "outcome": "banner",
            "stdout": stdout,
            "calls": len(own),
            "failing": failing,
        }
    if "asprintf: Function not implemented" in stderr and status != 0:
        length = len(stderr.encode())
        write = next(
            (
                call
                for call in own
                if call["name"] == "write" and call["ret"] == length
            ),
            None,
        )
        if write is None:
            raise GateFailure(
                TARGET,
                f"the asprintf message has no {length}-byte write in pid {pid}",
            )
        return {
            "pid": pid,
            "outcome": "asprintf-enosys",
            "stdout": stdout,
            "stderr": stderr,
            "calls": len(own),
            "write": write,
            "failing": failing,
        }
    if failing is None:
        raise GateFailure(
            TARGET,
            f"netcat exit={status} stdout={stdout!r} stderr={stderr!r} "
            "and no failing syscall was recorded",
        )
    return {
        "pid": pid,
        "outcome": "failure",
        "stdout": stdout,
        "stderr": stderr,
        "calls": len(own),
        "failing": failing,
    }


def judge_sshd(calls: list[dict], listener: int, client_status: int) -> dict:
    """Judge the sshd -D shape: listener, rexec child and a successful client."""
    if client_status != 0:
        raise GateFailure(TARGET, f"sshd client exited {client_status}")
    own = pid_calls(calls, listener)
    if not own:
        raise GateFailure(TARGET, f"listener pid {listener} wrote no call records")
    child = None
    for call in calls:
        if (
            call["ppid"] == listener
            and call["name"] == "execve"
            and "sshd-session" in call["args"]
        ):
            child = call["pid"]
            break
    if child is None:
        children = sorted({call["pid"] for call in calls if call["ppid"] == listener})
        raise GateFailure(
            TARGET, f"no rexec child of listener pid {listener} (children {children})"
        )
    child_calls = pid_calls(calls, child)
    return {
        "listener_pid": listener,
        "child_pid": child,
        "rexec": next(
            (call["args"].strip('"') for call in child_calls if call["name"] == "execve"),
            None,
        ),
        "listener_calls": len(own),
        "child_calls": len(child_calls),
        "fork": next(
            (call["line"] for call in own if call["name"] in ("proc_fork", "fork")),
            None,
        ),
        "accepted": next(
            (call["line"] for call in own if call["name"] in ("accept", "recv")), None
        ),
        "failing": first_failure(child_calls),
        "last": [call["line"] for call in child_calls[-6:]],
    }


def inject(image: Path, *args: str) -> None:
    if not UFS_INJECT.is_file():
        raise GateFailure(SETUP, f"missing host tool {UFS_INJECT}")
    command = [
        str(UFS_INJECT),
        "--offset",
        str(UFS_OFFSET),
        "--size",
        str(UFS_SIZE),
        str(image),
        *args,
    ]
    result = subprocess.run(command, capture_output=True, text=True, timeout=120)
    if result.returncode != 0:
        raise GateFailure(
            STAGE, (result.stderr or result.stdout).strip()[:400]
        )


def put(image: Path, host: Path, guest: str, mode: str = "0755") -> None:
    if not host.is_file():
        raise GateFailure(STAGE, f"missing host input {host}")
    inject(image, "put", str(host), guest, "--mode", mode, "--parents")


def stage_package(spec: PackageCase, image: Path) -> dict:
    binary = POOL / spec.pool
    if not binary.is_file():
        raise GateFailure(STAGE, f"missing pool binary {binary}")
    put(image, binary, spec.guest)
    staged = {spec.guest: sha256_file(binary)}
    for host, guest in spec.extra:
        put(image, Path(host), guest, "0644")
        staged[guest] = sha256_file(Path(host))
    return staged


def qemu_start(esp: Path, disk: Path, accel: str, smp: int, out: Path, total: int):
    vars_path = out / "ovmf-vars.fd"
    shutil.copyfile(s786.OVMF_VARS, vars_path)
    port = s786.pick_host_port()
    argv = s786.qemu_args(
        ARCH,
        accel,
        smp,
        str(esp),
        str(disk),
        str(vars_path),
        str(s786.OVMF_CODE),
        "none",
        port,
    )
    process = subprocess.Popen(
        argv,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        bufsize=0,
    )
    return process, s786.Serial(process, total), vars_path, port


def boot_to_shell(serial, accel: str) -> int:
    started = time.monotonic()
    serial.expect(r"^RavenBSD kernel 0\.1 \(x86_64\)", 240, BOOT)
    serial.expect(r"^svcd: root pivoted to UFS at /$", 180, BOOT)
    serial.expect(s786.LOGIN_PROMPT, 180, BOOT)
    serial.send("root")
    serial.expect(s786.PASSWORD_PROMPT, 30, BOOT)
    serial.send(PASSWORD)
    serial.expect(s786.SHELL_PROMPT, 120, BOOT)
    return int(round((time.monotonic() - started) * 1000))


MARK_B_PID = "K600-151-B-PID"
MARK_B_ARMED = "K600-151-B-ARMED"
MARK_B_EXIT = "K600-151-B-EXIT"
MARK_B_STDOUT = "K600-151-B-STDOUT-END"
MARK_B_STDERR = "K600-151-B-STDERR-END"
MARK_B_DONE = "K600-151-B-DONE"


def failure_command(spec: PackageCase, follow: bool) -> str:
    """Segment B: the failing operation, traced from the fault onward.

    The target starts, writes its own pid, then delays before the failing call
    (the case program sleeps). The filter is set on that exact pid while it
    waits, so the trace holds the calls at the fault rather than the loader's
    thousands of `map` records. netcat has no delay, so it is started after a
    shell-follow filter instead and identified by the loader open.
    """
    if follow:
        return (
            "/bin/dtrace -c; "
            "/bin/dtrace -p $$ -f -e 1; /bin/dtrace -p $$ -f -e 2; "
            f"echo {MARK_B_ARMED}; "
            f"{spec.guest} {spec.failure} >{OUT_FILE} 2>{ERR_FILE}; "
            f"echo {MARK_B_EXIT}=$?; "
            f"/bin/cat {OUT_FILE}; echo {MARK_B_STDOUT}; "
            f"/bin/cat {ERR_FILE}; echo {MARK_B_STDERR}; "
            "/bin/dtrace -d 1; /bin/dtrace -d 2; "
            f"/bin/dtrace -p $$ -f -r 16384; echo {MARK_B_DONE}"
        )
    return (
        f"/bin/rm -f {PID_FILE} {STATUS_FILE}; "
        f"( {spec.guest} {spec.failure} >{OUT_FILE} 2>{ERR_FILE}; "
        f"echo $? > {STATUS_FILE} ) & "
        f"while [ ! -s {PID_FILE} ]; do /bin/sleep 1; done; "
        f"target=$(/bin/cat {PID_FILE}); echo {MARK_B_PID}=$target; "
        "/bin/dtrace -p $target -e 1; /bin/dtrace -p $target -e 2; "
        f"echo {MARK_B_ARMED}; "
        "/bin/sleep 12; "
        "/bin/dtrace -d 1; /bin/dtrace -d 2; "
        "/bin/dtrace -p 0 -r 16384; "
        f"echo {MARK_B_EXIT}=$(/bin/cat {STATUS_FILE}); "
        f"/bin/cat {OUT_FILE}; echo {MARK_B_STDOUT}; "
        f"/bin/cat {ERR_FILE}; echo {MARK_B_STDERR}; "
        f"echo {MARK_B_DONE}"
    )


def segment(text: str, prefix: str) -> dict:
    """Parse one segment's exit, stdout, stderr and decoded trace."""
    status = marker_value(text, f"{prefix}-EXIT")
    stdout = between(text, rf"{re.escape(prefix)}-EXIT=\d+\n", f"{prefix}-STDOUT-END")
    stderr = between(text, rf"{prefix}-STDOUT-END\n", f"{prefix}-STDERR-END")
    return {
        "exit": status,
        "stdout": stdout,
        "stderr": stderr,
        "calls": records(text),
    }


def gawk_command(spec: PackageCase, accel: str) -> str:
    """Follow trace with a mid-startup drain so the late input open survives.

    gawk cannot report its own pid (the numeric formatter is the defect), so
    the shell follows its own children. The loader's `map` records fill the ring
    before the input open; the ring is drained once the startup has finished,
    then the follow filter is re-armed for the input read and the result write.
    """
    wait = 12 if accel == "kvm" else 40
    return (
        "/bin/dtrace -c; "
        "/bin/dtrace -p $$ -f -e 1; /bin/dtrace -p $$ -f -e 2; "
        f"( {spec.guest} {spec.failure} >{OUT_FILE} 2>{ERR_FILE}; "
        f"echo $? > {STATUS_FILE} ) & "
        "/bin/sleep 2; /bin/dtrace -p 0 -r 16384; "
        "/bin/dtrace -p $$ -f -e 1; /bin/dtrace -p $$ -f -e 2; "
        f"echo {MARK_B_ARMED}; "
        f"/bin/sleep {wait}; "
        "/bin/dtrace -d 1; /bin/dtrace -d 2; "
        "/bin/dtrace -p 0 -r 16384; "
        f"echo {MARK_B_EXIT}=$(/bin/cat {STATUS_FILE}); "
        f"/bin/cat {OUT_FILE}; echo {MARK_B_STDOUT}; "
        f"/bin/cat {ERR_FILE}; echo {MARK_B_STDERR}; "
        f"echo {MARK_B_DONE}"
    )


def run_package_case(serial, spec: PackageCase, accel: str) -> dict:
    start = len(serial.text)
    timeout = 120 if accel == "kvm" else 420
    follow = spec.name in ("netcat", "gawk")
    if spec.name == "gawk":
        serial.send(gawk_command(spec, accel))
    else:
        serial.send(failure_command(spec, follow))
    serial.expect(r"(?m)^dtrace: probe 2 enabled$", timeout, TRACE)
    if not follow:
        serial.expect(rf"(?m)^{re.escape(MARK_B_PID)}=(\d+)$", timeout, TRACE)
    serial.expect(rf"(?m)^{re.escape(MARK_B_DONE)}$", timeout, TRACE)
    text = serial.text[start:]
    marker = re.search(rf"(?m)^{re.escape(MARK_B_ARMED)}$", text)
    b_text = text[marker.start() :] if marker is not None else text
    failure = segment(b_text, "K600-151-B")
    if not failure["calls"]:
        raise GateFailure(TRACE, "the failure segment has no decoded calls")
    if follow:
        pid = follow_pid(spec, failure["calls"], failure["stdout"], failure["stderr"])
    else:
        pid = marker_value(text, MARK_B_PID)
        if pid is None:
            raise GateFailure(TRACE, f"no {MARK_B_PID} in the guest stream")
    if spec.name == "netcat":
        verdict = judge_netcat(
            failure["calls"], pid, failure["stdout"], failure["stderr"],
            failure["exit"],
        )
    else:
        verdict = judge_package(
            spec,
            failure["calls"],
            pid,
            failure["stdout"],
            failure["stderr"],
            failure["exit"],
        )
    return {
        "stdout": failure["stdout"],
        "stderr": failure["stderr"],
        "exit": failure["exit"],
        "verdict": verdict,
        "trace": pid_calls(failure["calls"], pid),
    }


def run_sshd_case(serial, accel: str, port: int) -> dict:
    """Trace the ``sshd -D`` daemon shape and connect the real client.

    The listener is the release service's daemon (`/tmp/sshd.pid`), the same
    ``sshd -D`` fork/rexec shape as the K600-140 image. The provider is armed on
    the listener pid with direct-child follow, the real client connects from the
    host through the QEMU host forward port 22, and the consumer's lines are the
    guest debug console (this serial stream).
    """
    start = len(serial.text)
    serial.send(
        "while [ ! -s /tmp/sshd.pid ]; do /bin/sleep 1; done; "
        "listener=$(/bin/cat /tmp/sshd.pid); echo K600-151-LISTENER=$listener; "
        "/bin/dtrace -c; "
        "/bin/dtrace -p $listener -f -e 1; "
        "/bin/dtrace -p $listener -f -e 2; "
        "echo K600-151-ARMED"
    )
    timeout = 120 if accel == "kvm" else 420
    serial.expect(r"(?m)^K600-151-LISTENER=(\d+)$", timeout, TRACE)
    serial.expect(r"(?m)^dtrace: probe 2 enabled$", timeout, TRACE)
    rc, output = sg.host_ssh_pty(
        port, "root", PASSWORD, "/bin/true", timeout, timeout
    )
    if rc != 0:
        raise GateFailure(
            TARGET, f"sshd client exited {rc}: {output[-200:]!r}"
        )
    serial.send(
        "/bin/dtrace -d 1; /bin/dtrace -d 2; "
        "/bin/dtrace -p 0 -r 32768; "
        f"echo K600-151-CLIENT={rc}; echo K600-151-DONE"
    )
    serial.expect(r"(?m)^K600-151-DONE$", timeout, TRACE)
    text = serial.text[start:]
    listener = marker_value(text, "K600-151-LISTENER")
    client_status = marker_value(text, "K600-151-CLIENT")
    if listener is None or client_status is None:
        raise GateFailure(TRACE, "missing listener/client markers")
    calls = records(text)
    verdict = judge_sshd(calls, listener, client_status)
    return {
        "trace": pid_calls(calls, listener) + pid_calls(calls, verdict["child_pid"]),
        "verdict": verdict,
        "exit": client_status,
    }


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(prog="k600-151-real-bugs")
    parser.add_argument("--case", required=True, choices=tuple(PACKAGE_CASES) + ("sshd-d",))
    parser.add_argument("--arch", default=ARCH, choices=(ARCH,))
    parser.add_argument("--accel", required=True, choices=("kvm", "tcg"))
    parser.add_argument("--smp", required=True, type=int)
    parser.add_argument("--esp", required=True)
    parser.add_argument("--disk", required=True)
    parser.add_argument("--out", required=True)
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    try:
        return run(parse_args(argv))
    except GateFailure as error:
        log(f"FAIL stage={error.stage} detail={error.detail}")
        return EXIT_STAGE[error.stage]


def run(args: argparse.Namespace) -> int:
    esp = Path(args.esp).resolve()
    disk = Path(args.disk).resolve()
    out = Path(args.out).resolve()
    for path in (esp, disk):
        if not path.is_file():
            raise GateFailure(IMAGE, f"missing input {path}")
    if args.accel == "kvm" and not os.access("/dev/kvm", os.R_OK | os.W_OK):
        raise GateFailure(SETUP, "/dev/kvm is not accessible")
    if shutil.which("qemu-system-x86_64") is None:
        raise GateFailure(SETUP, "qemu-system-x86_64 is required")
    out.mkdir(parents=True, exist_ok=True)
    suffix = f"{ARCH}-{args.accel}-smp{args.smp}"
    run_dir = ROOT / "build" / "k600-151" / "cases"
    run_dir.mkdir(parents=True, exist_ok=True)
    image = run_dir / f"root-{args.case}-{suffix}.img"
    shutil.copyfile(disk, image)
    staged: dict[str, str] = {}
    if args.case != "sshd-d":
        staged = stage_package(PACKAGE_CASES[args.case], image)
    serial_path = out / f"raw-{args.case}-{suffix}.log"
    manifest_path = out / f"manifest-{args.case}-{suffix}.json"
    trace_path = out / f"trace-{args.case}-{suffix}.log"
    guest_path = out / f"guest-{args.case}-{suffix}.txt"

    attempt_total = 1200 if args.accel == "kvm" else 1800
    process, serial, vars_path, port = qemu_start(
        esp, image, args.accel, args.smp, out, attempt_total
    )
    boot_ms = None
    result: dict = {}
    failure = None
    qemu_exit = None
    try:
        boot_ms = boot_to_shell(serial, args.accel)
        if args.case == "sshd-d":
            result = run_sshd_case(serial, args.accel, port)
        else:
            result = run_package_case(serial, PACKAGE_CASES[args.case], args.accel)
        serial.send("/sbin/poweroff")
        serial.expect(r"(?m)^power: poweroff$", 120, SHUTDOWN)
        try:
            qemu_exit = process.wait(timeout=60)
        except subprocess.TimeoutExpired:
            raise GateFailure(SHUTDOWN, "QEMU did not exit after `power: poweroff`") from None
        if qemu_exit != 0:
            raise GateFailure(SHUTDOWN, f"QEMU exited with {qemu_exit}")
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

    verdict = result.get("verdict", {}) if failure is None else {}
    trace_text = "\n".join(call["line"] for call in result.get("trace", [])) + "\n"
    trace_path.write_text(trace_text, encoding="utf-8")
    guest_path.write_text(
        f"stdout:\n{result.get('stdout', '')}\nstderr:\n{result.get('stderr', '')}\n",
        encoding="utf-8",
    )
    record = {
        "ticket": TICKET,
        "case": args.case,
        "arch": ARCH,
        "accel": args.accel,
        "smp": args.smp,
        "commit": git_head(),
        "boot_to_prompt_ms": boot_ms,
        "staged": staged,
        "exit": result.get("exit"),
        "startup": result.get("startup"),
        "verdict": verdict,
        "esp": {
            "path": os.path.relpath(esp, ROOT),
            "bytes": esp.stat().st_size,
            "sha256": sha256_file(esp),
        },
        "root": {
            "path": os.path.relpath(image, ROOT),
            "source": os.path.relpath(disk, ROOT),
            "bytes": image.stat().st_size,
            "sha256": sha256_file(image),
        },
        "serial": {
            "path": os.path.relpath(serial_path, out),
            "bytes": serial_path.stat().st_size,
            "sha256": sha256_file(serial_path),
        },
        "qemu_exit": qemu_exit,
        "passed": failure is None,
        "failure_stage": failure.stage if failure else None,
        "failure_detail": failure.detail if failure else None,
    }
    manifest_path.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
    if failure is not None:
        for line in serial.text.splitlines()[-20:]:
            print(f"serial: {line}")
        log(f"manifest {manifest_path}")
        raise failure
    if args.case == "sshd-d":
        failing = verdict.get("failing")
        detail = (
            f"failing={failing['name']}({failing['args']}) ret={failing['ret']} errno={failing['errno']}"
            if failing
            else "failing=none"
        )
        log(
            f"PASS boot_to_prompt={boot_ms}ms listener={verdict['listener_pid']} "
            f"child={verdict['child_pid']} {detail}"
        )
    elif verdict.get("outcome") in ("banner", "failure", "asprintf-enosys"):
        failing = verdict.get("failing")
        detail = (
            f"failing={failing['name']}({failing['args']}) ret={failing['ret']} errno={failing['errno']}"
            if failing
            else "failing=none"
        )
        log(
            f"PASS boot_to_prompt={boot_ms}ms netcat pid={verdict['pid']} "
            f"outcome={verdict['outcome']} {detail}"
        )
    else:
        failing = verdict.get("failing")
        detail = (
            f"failing={failing['name']}({failing['args']}) ret={failing['ret']} errno={failing['errno']}"
            if failing
            else "failing=none"
        )
        log(
            f"PASS boot_to_prompt={boot_ms}ms {args.case} pid={verdict['pid']} "
            f"exit={result.get('exit')} {detail}"
        )
    log(f"manifest {manifest_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
