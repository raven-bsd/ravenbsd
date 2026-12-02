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
SSHD_PORT = 2223
SSHD_PID_FILE = "/tmp/k600-151-sshd.pid"
SSHD_LOG = "/tmp/k600-151-sshd.log"
OUT_FILE = "/tmp/k600-151.out"
ERR_FILE = "/tmp/k600-151.err"
MARK_ARMED = "K600-151-ARMED"
MARK_EXIT = "K600-151-EXIT"
MARK_STDOUT = "K600-151-STDOUT-END"
MARK_STDERR = "K600-151-STDERR-END"
MARK_DONE = "K600-151-DONE"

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
    result = subprocess.run(
        ["git", "rev-parse", "HEAD"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=15,
        check=False,
    )
    return result.stdout.strip() if result.returncode == 0 else ""


def records(text: str) -> list[dict]:
    """Every decoded strace call in `text`."""
    return sg.parse_calls(text)


def target_pids(calls: list[dict], exec_path: str) -> list[int]:
    """The pids that executed `exec_path`, in trace order."""
    pids: list[int] = []
    for call in calls:
        if call["name"] == "execve" and exec_path in call["args"]:
            if call["pid"] not in pids:
                pids.append(call["pid"])
    if not pids:
        raise GateFailure(TARGET, f"no execve of {exec_path} in the trace")
    return pids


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
    argv: str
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
        argv="-e 'printf qq{%.3f\\n}, 5.006'",
        stderr="panic: frexp: *float*",
        exit=255,
        needle="/opt/k600/perl/perl",
    ),
    "zsh": PackageCase(
        name="zsh",
        pool="zsh/dest/usr/bin/zsh",
        guest="/opt/k600/zsh/zsh",
        argv="-f /opt/k600/zsh/function.zsh",
        stdout="zsh-fn-not-loaded",
        stderr="function definition file not found",
        exit=1,
        needle="/opt/k600/zsh/functions/is-at-least",
        extra=(
            ("zsh/dest/usr/lib/libtinfo.so.6", "/lib/libtinfo.so.6"),
            (str(FIXTURES / "zsh-functions" / "is-at-least"), "/opt/k600/zsh/functions/is-at-least"),
            (str(FIXTURES / "zsh-function.zsh"), "/opt/k600/zsh/function.zsh"),
        ),
    ),
    "gawk": PackageCase(
        name="gawk",
        pool="gawk/dest/usr/bin/gawk",
        guest="/opt/k600/gawk/gawk",
        argv="'$2 > 1 { total += $2 } END { print total, 6 * 7 }' /opt/k600/gawk/input.txt",
        stdout="0 1",
        exit=0,
        extra=((str(FIXTURES / "gawk-column.txt"), "/opt/k600/gawk/input.txt"),),
    ),
    "netcat": PackageCase(
        name="netcat",
        pool="netcat-openbsd/dest/usr/bin/nc",
        guest="/opt/k600/netcat/nc",
        argv="-w 3 127.0.0.1 22",
        stdout="SSH-2.0",
        exit=0,
        needle="/opt/k600/netcat/nc",
    ),
}


def judge_package(
    spec: PackageCase, calls: list[dict], stdout: str, stderr: str, status: int
) -> dict:
    """Judge one package run against its documented failure."""
    pids = target_pids(calls, spec.guest)
    pid = pids[0]
    own = pid_calls(calls, pid)
    if not own:
        raise GateFailure(TARGET, f"pid {pid} executed but wrote no call records")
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
    failing = first_failure(own)
    return {
        "pid": pid,
        "execve": next(
            (call["line"] for call in own if call["name"] == "execve"), None
        ),
        "calls": len(own),
        "failing": failing,
        "paths": path_calls(own, spec.needle) if spec.needle else [],
        "exit_reproduced": status == spec.exit,
        "symptom_reproduced": True,
        "last": [call["line"] for call in own[-6:]],
    }


def judge_netcat(
    spec: PackageCase, calls: list[dict], stdout: str, stderr: str, status: int
) -> dict:
    """Judge the nc loopback row: either the banner or a recorded failing call."""
    pids = target_pids(calls, spec.guest)
    pid = pids[0]
    own = pid_calls(calls, pid)
    failing = first_failure(own)
    if stdout.startswith("SSH-2.0") and status == 0:
        return {
            "pid": pid,
            "outcome": "banner",
            "stdout": stdout,
            "calls": len(own),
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
    return process, s786.Serial(process, total), vars_path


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


def package_command(spec: PackageCase) -> str:
    return (
        "/bin/dtrace -c; self=$$; "
        "/bin/dtrace -p $self -f -e 1; /bin/dtrace -p $self -f -e 2; "
        f"echo {MARK_ARMED}; "
        f"{spec.guest} {spec.argv} >{OUT_FILE} 2>{ERR_FILE}; "
        f"echo {MARK_EXIT}=$?; "
        f"/bin/cat {OUT_FILE}; echo {MARK_STDOUT}; "
        f"/bin/cat {ERR_FILE}; echo {MARK_STDERR}; "
        "/bin/dtrace -d 1; /bin/dtrace -d 2; "
        f"/bin/dtrace -p $self -f -r 16384; echo {MARK_DONE}"
    )


def run_package_case(serial, spec: PackageCase, accel: str) -> dict:
    start = len(serial.text)
    serial.send(package_command(spec))
    serial.expect(r"(?m)^dtrace: probe 2 enabled$", 60 if accel == "kvm" else 240, TRACE)
    serial.expect(rf"(?m)^{re.escape(MARK_DONE)}$", 120 if accel == "kvm" else 420, TRACE)
    text = serial.text[start:]
    status = marker_value(text, MARK_EXIT)
    if status is None:
        raise GateFailure(TRACE, f"no {MARK_EXIT} in the guest stream")
    stdout = between(
        text, rf"{MARK_EXIT}=\d+\n", re.escape(MARK_STDOUT)
    )
    stderr = between(text, rf"{MARK_STDOUT}\n", re.escape(MARK_STDERR))
    trace = between(text, rf"{MARK_STDERR}\n", re.escape(MARK_DONE))
    if not records(trace):
        raise GateFailure(TRACE, "the trace segment has no decoded calls")
    calls = records(trace)
    if spec.name == "netcat":
        verdict = judge_netcat(spec, calls, stdout, stderr, status)
    else:
        verdict = judge_package(spec, calls, stdout, stderr, status)
    return {
        "stdout": stdout,
        "stderr": stderr,
        "exit": status,
        "verdict": verdict,
        "trace": trace,
    }


def sshd_start(serial, accel: str) -> int:
    start = len(serial.text)
    serial.send(
        f"/sbin/sshd -D -p {SSHD_PORT} -o PidFile={SSHD_PID_FILE} "
        f">{SSHD_LOG} 2>&1 &"
    )
    serial.send(f"/bin/sleep 2; /bin/cat {SSHD_PID_FILE}; echo K600-151-SSHD-PID=$?")
    serial.expect(r"(?m)^K600-151-SSHD-PID=0$", 60, TRACE)
    match = re.search(r"(?m)^(\d+)$", serial.text[start:])
    if match is None:
        raise GateFailure(TRACE, f"no listener pid in {SSHD_PID_FILE}")
    return int(match.group(1))


def run_sshd_case(serial, accel: str) -> dict:
    listener = sshd_start(serial, accel)
    start = len(serial.text)
    serial.send(
        f"/bin/dtrace -c; /bin/dtrace -p {listener} -f -e 1; "
        f"/bin/dtrace -p {listener} -f -e 2; echo {MARK_ARMED}"
    )
    serial.expect(r"(?m)^dtrace: probe 2 enabled$", 60 if accel == "kvm" else 240, TRACE)
    serial.send(
        f"/bin/ssh -tt -p {SSHD_PORT} -o StrictHostKeyChecking=no "
        "-o UserKnownHostsFile=/dev/null -o PreferredAuthentications=password "
        "-o PubkeyAuthentication=no -o NumberOfPasswordPrompts=1 "
        f"root@127.0.0.1 /bin/true; echo {MARK_EXIT}=$?"
    )
    serial.expect(r"(?i)password:", 60 if accel == "kvm" else 240, TRACE)
    serial.send(PASSWORD)
    serial.expect(rf"(?m)^{re.escape(MARK_EXIT)}=(\d+)$", 120 if accel == "kvm" else 420, TRACE)
    client_status = marker_value(serial.text[start:], MARK_EXIT)
    serial.send(f"/bin/dtrace -d 1; /bin/dtrace -d 2; /bin/dtrace -p {listener} -f -r 32768")
    serial.send(f"echo {MARK_DONE}")
    serial.expect(rf"(?m)^{re.escape(MARK_DONE)}$", 120 if accel == "kvm" else 420, TRACE)
    text = serial.text[start:]
    calls = records(text)
    verdict = judge_sshd(calls, listener, client_status)
    return {"trace": text, "verdict": verdict, "exit": client_status}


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
    process, serial, vars_path = qemu_start(
        esp, image, args.accel, args.smp, out, attempt_total
    )
    boot_ms = None
    result: dict = {}
    failure = None
    qemu_exit = None
    try:
        boot_ms = boot_to_shell(serial, args.accel)
        if args.case == "sshd-d":
            result = run_sshd_case(serial, args.accel)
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
    trace_text = result.get("trace", "")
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
    elif verdict.get("outcome") in ("banner", "failure"):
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
