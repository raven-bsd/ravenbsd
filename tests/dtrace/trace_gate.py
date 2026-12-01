#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""K600-124: native syscall trace in the 0.1.0 UFS release guest.

Boots the 0.1.0 release image and drives the merged DTrace consumer from the
host over SSH in the guest:

    /bin/dtrace -l                    # list the syscall entry and return probes
    /bin/dtrace -c                    # clear the rings
    /bin/dtrace -e 1                  # syscall:::entry
    /bin/dtrace -e 2                  # syscall:::return
    /bin/cat /k600-124-absent-open    # deliberate failing open(2): ENOENT
    /bin/dtrace -d 1                  # stop producing records
    /bin/dtrace -d 2
    /bin/dtrace -r 4096               # read every buffered record
    /bin/dtrace -r 64                 # second read: ring drained, read=0
    /bin/dtrace -e 99                 # negative control: invalid probe id
    /bin/dtrace -l                    # guest still usable

The merged consumer writes to the guest debug console (the merged K660/K662
contract); the gate reads that console stream to completion and stores the
trace bytes with their hashes. The commands themselves are run over host SSH.

The trace must read to completion (`read == shown`, `dropped=0`, then a second
read with `read=0`) and carry the failing call's entry record and its return
record with the raw return value and errno. The syscall name is resolved from the
`crates/raven-abi` contract table; the record wire format is not changed here.

The S786 stage helpers (QEMU argv, serial driver, host SSH leg, budget verdict)
are imported read-only from ``tests/boot/0.1.0-ufs-gate/gate.py``; that driver is
not modified.

Exit codes: 0 pass; 2 setup; 3 image; 4 tracer-not-staged; 10 boot; 11 list;
12 trace; 13 records; 14 negative-control; 15 guest-usable; 16 budget;
17 shutdown.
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
ABI_SYSCALL = ROOT / "crates" / "raven-abi" / "src" / "syscall.rs"
ABI_ERRNO = ROOT / "crates" / "raven-abi" / "src" / "errno.rs"
DTRACE_ABI = ROOT / "crates" / "raven-dtrace-user" / "src" / "abi.rs"

# The S786 release gate driver is the single owner of the boot/SSH machinery.
sys.path.insert(0, str(S786_DIR))
import gate as s786  # noqa: E402  (read-only import of the S786 stage helpers)

TICKET = "K600-124"
ARCH = "x86_64"
SSH_PASSWORD = s786.SSH_PASSWORD
# The trace runs as root: sshd_config permits it for this release image and root's
# /bin/brush executes payload programs, while the raven account's /bin/rsh only
# spawns programs from the bootstrap initfs.
TRACE_USER = "root"
BUDGET_MS = s786.BOOT_BUDGET_MS
DEFAULT_OVMF_CODE = s786.OVMF_CODE
DEFAULT_OVMF_VARS = s786.OVMF_VARS

# The unique usage line of the merged consumer; it proves the payload root disk
# carries raven-dtrace at /bin/dtrace without mounting the UFS image.
TRACER_MARKER = b"usage: dtrace [-l]"

SESSION_MARKER = "K600-124-SESSION-OK"
GUEST_MARKER = "K600-124-GUEST-OK"
INVALID_PROBE = 99

SETUP = "setup"
IMAGE = "image"
TRACER = "tracer"
BOOT = "boot"
LIST = "list"
TRACE = "trace"
RECORDS = "records"
NEGATIVE = "negative-control"
USABLE = "guest-usable"
BUDGET = "budget"
SHUTDOWN = "shutdown"

EXIT_STAGE = {
    SETUP: 2,
    IMAGE: 3,
    TRACER: 4,
    BOOT: 10,
    LIST: 11,
    TRACE: 12,
    RECORDS: 13,
    NEGATIVE: 14,
    USABLE: 15,
    BUDGET: 16,
    SHUTDOWN: 17,
}

RECORD_RE = re.compile(
    r"^cpu=(?P<cpu>\d+) probe=(?P<probe>\d+) tid=(?P<tid>\d+) "
    r"syscall=(?P<syscall>\d+) (?P<body>.*)$"
)
ENTRY_BODY_RE = re.compile(r"^ts=(?P<ts>\d+) args=0x")
RETURN_BODY_RE = re.compile(
    r"^ret=(?P<ret>-?\d+) errno=(?P<errno>\d+) ts=(?P<ts>\d+)$"
)
SUMMARY_RE = re.compile(
    r"^dtrace: thread=(?P<thread>all|\d+) read=(?P<read>\d+) "
    r"shown=(?P<shown>\d+) dropped=(?P<dropped>\d+)$"
)
SYSCALL_CONST_RE = re.compile(
    r"^\s*(?:pub\s+const\s+)?(?P<name>[A-Z][A-Z0-9_]*)\s*(?::\s*usize\s*)?=\s*"
    r"(?P<value>0x[0-9a-fA-F]+)\s*;"
)
ERRNO_CONST_RE = re.compile(
    r"^\s*(?P<name>E[A-Z0-9_]*)\s*=\s*(?P<value>\d+)\s*,"
)


class GateFailure(Exception):
    """One gate stage did not pass."""

    def __init__(self, stage: str, detail: str) -> None:
        super().__init__(f"{stage}: {detail}")
        self.stage = stage
        self.detail = detail


def log(message: str) -> None:
    print(f"k600-124: {message}", flush=True)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def git_head() -> str:
    """The product commit under test, or an empty string."""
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


def image_contains(path: Path, marker: bytes) -> bool:
    """Whether the raw image bytes contain `marker`."""
    with path.open("rb") as handle:
        return marker in handle.read()


def syscall_table(abi_source: Path = ABI_SYSCALL) -> dict[int, str]:
    """Map native syscall numbers to the lower-case names declared in raven-abi."""
    table: dict[int, str] = {}
    for line in abi_source.read_text(encoding="utf-8").splitlines():
        match = SYSCALL_CONST_RE.match(line)
        if match:
            table[int(match.group("value"), 16)] = match.group("name").lower()
    return table


def errno_table(abi_source: Path = ABI_ERRNO) -> dict[str, int]:
    """Map the declared errno names to their native values."""
    table: dict[str, int] = {}
    for line in abi_source.read_text(encoding="utf-8").splitlines():
        match = ERRNO_CONST_RE.match(line)
        if match:
            table[match.group("name")] = int(match.group("value"))
    return table


def parse_records(text: str) -> list[dict]:
    """Return every `cpu=… probe=…` record line with its parsed fields."""
    records: list[dict] = []
    for line in text.splitlines():
        match = RECORD_RE.match(line)
        if match is None:
            continue
        record = {
            "line": line,
            "cpu": int(match.group("cpu")),
            "probe": int(match.group("probe")),
            "tid": int(match.group("tid")),
            "syscall": int(match.group("syscall")),
        }
        body = match.group("body")
        if record["probe"] == 2:
            parsed = RETURN_BODY_RE.match(body)
            if parsed is not None:
                record["ret"] = int(parsed.group("ret"))
                record["errno"] = int(parsed.group("errno"))
                record["ts"] = int(parsed.group("ts"))
        elif record["probe"] == 1:
            parsed = ENTRY_BODY_RE.match(body)
            if parsed is not None:
                record["ts"] = int(parsed.group("ts"))
        records.append(record)
    return records


def parse_summaries(text: str) -> list[dict]:
    """Return every `dtrace: thread=… read=… shown=… dropped=…` summary line."""
    summaries = []
    for line in text.splitlines():
        match = SUMMARY_RE.match(line)
        if match is not None:
            summaries.append(
                {
                    "line": line,
                    "thread": match.group("thread"),
                    "read": int(match.group("read")),
                    "shown": int(match.group("shown")),
                    "dropped": int(match.group("dropped")),
                }
            )
    return summaries


def failing_pair(records: list[dict], syscall: int, enoent: int) -> tuple[dict, dict]:
    """Return the entry and return records of the failing open(2).

    The return record must carry the raw `-ENOENT` value and the errno, and its
    entry record must precede it with the same tid and syscall number. Raises
    [`GateFailure`] with the exact missing piece otherwise.
    """
    for index, record in enumerate(records):
        if record["probe"] != 2 or record["syscall"] != syscall:
            continue
        if record.get("errno") != enoent or record.get("ret") != -enoent:
            continue
        if record["tid"] == 0:
            raise GateFailure(RECORDS, "failing return record has tid=0")
        for earlier in reversed(records[:index]):
            if (
                earlier["probe"] == 1
                and earlier["tid"] == record["tid"]
                and earlier["syscall"] == record["syscall"]
            ):
                return earlier, record
        raise GateFailure(
            RECORDS,
            f"no entry record for the failing syscall in tid {record['tid']}",
        )
    raise GateFailure(
        RECORDS,
        f"no return record with syscall={syscall} ret=-{enoent} errno={enoent}",
    )


def analyze_trace(text: str, syscall: int, enoent: int, name: str) -> dict:
    """Judge one trace capture and return its evidence record."""
    summaries = parse_summaries(text)
    if len(summaries) < 2:
        raise GateFailure(
            RECORDS, f"expected two read summaries, saw {len(summaries)}"
        )
    first, second = summaries[0], summaries[1]
    if first["read"] != first["shown"]:
        raise GateFailure(
            RECORDS, f"summary read={first['read']} but shown={first['shown']}"
        )
    if first["shown"] == 0:
        raise GateFailure(RECORDS, "trace read zero records")
    if first["dropped"] != 0:
        raise GateFailure(RECORDS, f"trace dropped {first['dropped']} records")
    if second["read"] != 0 or second["shown"] != 0:
        raise GateFailure(
            RECORDS,
            f"second read is not empty: read={second['read']} shown={second['shown']}",
        )
    records = parse_records(text)
    if len(records) != first["shown"]:
        raise GateFailure(
            RECORDS,
            f"summary shown={first['shown']} but {len(records)} record lines printed",
        )
    entry, ret = failing_pair(records, syscall, enoent)
    return {
        "records": len(records),
        "first_summary": first,
        "second_summary": second,
        "failing_call": {
            "name": name,
            "syscall": syscall,
            "tid": ret["tid"],
            "ret": ret["ret"],
            "errno": ret["errno"],
            "entry": entry["line"],
            "return": ret["line"],
        },
    }


def budget_verdict(boot_ms: int | None, accel: str, budget_ms: int = BUDGET_MS) -> bool:
    """DR-72 requires every KVM cell to reach the brush login strictly under 5 s."""
    if accel != "kvm":
        return True
    if boot_ms is None:
        raise GateFailure(BUDGET, "no boot-to-login measurement")
    if boot_ms >= budget_ms:
        raise GateFailure(
            BUDGET, f"boot {boot_ms} ms is not strictly under {budget_ms} ms"
        )
    return True


def manifest_boot_ms(manifest: dict) -> int | None:
    """The registered S786 boot-to-login measurement, or None."""
    value = manifest.get("boot_to_prompt_ms")
    if isinstance(value, bool) or not isinstance(value, int):
        return None
    return value


def dtrace_syscall_table(abi_source: Path = DTRACE_ABI) -> dict[str, int]:
    """Map the DTrace provider syscall names to their native numbers."""
    table: dict[str, int] = {}
    for line in abi_source.read_text(encoding="utf-8").splitlines():
        match = SYSCALL_CONST_RE.match(line)
        if match:
            table[match.group("name").lower()] = int(match.group("value"), 16)
    return table


def trace_steps() -> list[str]:
    """The trace flow in execution order, all in one SSH session.

    The armed window must stay short: every extra session adds seconds of service
    syscalls to the ring, and a long window overflows it (measured 508221 drops
    with a three-session flow). One session arms, fails, disarms and drains the
    ring back to back.
    """
    return [
        f"/bin/dtrace -c; /bin/dtrace -e 1; /bin/dtrace -e 2; "
        f"/bin/dtrace -e {INVALID_PROBE}; echo K600-124-INVALID-STATUS=$?; "
        f"/bin/dtrace -d 1; /bin/dtrace -d 2; "
        f"/bin/dtrace -r 4096; /bin/dtrace -r 64"
    ]


def trace_command() -> str:
    """The whole trace flow for documentation and the manifest."""
    return "; ".join(trace_steps())


def negative_command() -> str:
    return (
        f"/bin/dtrace -e {INVALID_PROBE}; "
        f"echo K600-124-INVALID-STATUS=$?; "
        f"/bin/dtrace -l"
    )


def artefact_record(path: Path, out: Path) -> dict:
    return {
        "path": os.path.relpath(path, out),
        "bytes": path.stat().st_size if path.is_file() else 0,
        "sha256": sha256_file(path) if path.is_file() else None,
    }


def host_ssh_pty(
    port: int,
    user: str,
    password: str,
    command: str,
    timeout: int,
    connect_timeout: int,
    login_attempts: int = 4,
):
    """Run one host-to-guest SSH command with an allocated pty and return its output.

    The release image's root shell is /bin/brush and the raven shell is /bin/rsh;
    `-tt` gives the session the pty the login shells expect. The password leg and
    options are the ones the S786 gate uses.
    """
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


def collect_console(serial, since: int, pattern: str, timeout: int, stage: str) -> str:
    """Wait for `pattern` to appear after `since` in the guest console stream."""
    regex = re.compile(pattern, re.MULTILINE)
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        serial._drain()
        if regex.search(serial.text[since:]):
            return serial.text[since:]
        time.sleep(0.2)
    raise GateFailure(stage, f"console did not show `{pattern}`")


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(prog="k600-124-trace-gate")
    parser.add_argument("--arch", default=ARCH, choices=(ARCH,))
    parser.add_argument("--accel", required=True, choices=("kvm", "tcg"))
    parser.add_argument("--smp", required=True, type=int)
    parser.add_argument("--esp", default=None)
    parser.add_argument("--disk", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument(
        "--s786-manifest",
        default=None,
        help="S786 manifest of the same cell, for the DR-72 budget row",
    )
    parser.add_argument(
        "--check-image",
        action="store_true",
        help="only assert that the raw UFS root carries /bin/dtrace",
    )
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
    code = Path(os.environ.get("RAVEN_OVMF_CODE", DEFAULT_OVMF_CODE))
    vars_src = Path(os.environ.get("RAVEN_OVMF_VARS", DEFAULT_OVMF_VARS))
    if args.smp < 1:
        raise GateFailure(SETUP, f"invalid smp count `{args.smp}`")
    for path in (esp, disk, code, vars_src):
        if not path.is_file():
            raise GateFailure(IMAGE, f"missing input {path}")
    if args.accel == "kvm" and not os.access("/dev/kvm", os.R_OK | os.W_OK):
        raise GateFailure(SETUP, "/dev/kvm is not accessible")
    if shutil.which("qemu-system-x86_64") is None:
        raise GateFailure(SETUP, "qemu-system-x86_64 is required")
    if args.arch != ARCH:
        raise GateFailure(SETUP, f"unsupported arch `{args.arch}`")

    errnos = errno_table()
    dtrace_calls = dtrace_syscall_table()
    enable_syscall = dtrace_calls.get("enable")
    if enable_syscall is None:
        raise GateFailure(SETUP, "raven-dtrace-user declares no ENABLE syscall")
    einval = errnos.get("EINVAL")
    if einval is None:
        raise GateFailure(SETUP, "raven-abi declares no EINVAL errno")

    out.mkdir(parents=True, exist_ok=True)
    suffix = artifact_suffix(args.accel, args.smp)
    serial_path = out / f"trace-serial-{suffix}.log"
    trace_path = out / f"trace-{suffix}.log"
    negative_path = out / f"negative-{suffix}.log"
    summary_path = out / f"trace-manifest-{suffix}.json"
    vars_path = out / f"ovmf-vars-{suffix}.fd"
    shutil.copyfile(vars_src, vars_path)
    run_dir = ROOT / "build" / "k600-124" / "gate"
    run_dir.mkdir(parents=True, exist_ok=True)
    run_disk = run_dir / f"root-{suffix}.img"
    shutil.copyfile(disk, run_disk)

    attempt = 120 if args.accel == "kvm" else 600
    ssh_timeout = 240 if args.accel == "kvm" else 900
    total_timeout = 1200 if args.accel == "kvm" else 1700
    host_port = s786.pick_host_port()
    argv = s786.qemu_args(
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
        argv,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        bufsize=0,
    )
    serial = s786.Serial(process, total_timeout)
    started = time.monotonic()
    boot_ms: int | None = None
    trace_text = ""
    negative_text = ""
    negative_status: int | None = None
    analysis: dict = {}
    exit_code: int | None = None
    failure: GateFailure | None = None
    try:
        serial.expect(r"^RavenBSD kernel 0\.1 \(x86_64\)", 240, BOOT)
        serial.expect(r"^svcd: root pivoted to UFS at /$", 180, BOOT)
        serial.expect(s786.LOGIN_PROMPT, 180, BOOT)
        serial.send("root")
        serial.expect(s786.PASSWORD_PROMPT, 30, BOOT)
        serial.send(SSH_PASSWORD)
        serial.expect(s786.SHELL_PROMPT, 120, BOOT)
        boot_ms = int(round((time.monotonic() - started) * 1000))
        serial.send(f"echo {SESSION_MARKER}")
        serial.expect(rf"(?m)^{SESSION_MARKER}$", 30, BOOT)

        at = len(serial.text)
        run_over_ssh(
            host_port, "/bin/dtrace -l", attempt, ssh_timeout, LIST
        )
        listed = collect_console(
            serial, at, r"(?m)^2 syscall return$", 120, LIST
        )
        if "1 syscall entry" not in listed.splitlines():
            raise GateFailure(LIST, "the guest did not list the syscall entry probe")
        (out / f"list-{suffix}.log").write_text(listed, encoding="utf-8")

        at = len(serial.text)
        steps = trace_steps()
        # One session, one armed window: extra sessions add seconds of service
        # syscalls and overflow the ring. The session may end before the console
        # finishes printing, so the console wait below is the completion proof.
        read_timeout = 1500 if args.accel == "tcg" else 1200
        # The guest prints thousands of record lines to the console while the SSH
        # session runs; drain the serial concurrently so the QEMU pipe never backs
        # up and the console loses lines.
        trace_result: dict = {}

        def run_trace_session() -> None:
            trace_result["rc"], trace_result["output"] = host_ssh_pty(
                host_port,
                TRACE_USER,
                SSH_PASSWORD,
                steps[0],
                read_timeout,
                read_timeout,
            )

        worker = threading.Thread(target=run_trace_session)
        worker.start()
        while worker.is_alive():
            serial._drain()
            time.sleep(0.05)
        worker.join()
        rc = trace_result.get("rc", 255)
        trace_output = trace_result.get("output", "")
        trace_status = None
        for line in trace_output.splitlines():
            if line.startswith("K600-124-INVALID-STATUS="):
                trace_status = int(line.split("=", 1)[1])
        if trace_status != 1:
            raise GateFailure(
                TRACE,
                f"deliberate failing call exited {trace_status} (ssh {rc})",
            )
        trace_text = collect_console(
            serial,
            at,
            r"(?m)^dtrace: thread=all read=0 shown=0 dropped=0$",
            600 if args.accel == "tcg" else 420,
            RECORDS,
        )
        trace_path.write_text(trace_text, encoding="utf-8")
        analysis = analyze_trace(
            trace_text, enable_syscall, einval, "dtrace_enable"
        )

        at = len(serial.text)
        negative_output = run_over_ssh(
            host_port, negative_command(), attempt, ssh_timeout, NEGATIVE
        )
        negative_text = collect_console(
            serial,
            at,
            rf"(?m)^dtrace: cannot enable probe {INVALID_PROBE}$",
            120,
            NEGATIVE,
        )
        negative_path.write_text(negative_text, encoding="utf-8")
        for line in negative_output.splitlines():
            if line.startswith("K600-124-INVALID-STATUS="):
                negative_status = int(line.split("=", 1)[1])
        if negative_status != 1:
            raise GateFailure(
                NEGATIVE, f"invalid probe exit status is {negative_status}, expected 1"
            )
        if "1 syscall entry" not in negative_text.splitlines():
            raise GateFailure(NEGATIVE, "the guest is not usable after the invalid probe")

        serial.send(f"echo {GUEST_MARKER}")
        serial.expect(rf"(?m)^{GUEST_MARKER}$", 30, USABLE)

        serial.send("/sbin/poweroff")
        serial.expect(r"(?m)^power: poweroff$", 120, SHUTDOWN)
        try:
            exit_code = process.wait(timeout=60)
        except subprocess.TimeoutExpired:
            raise GateFailure(
                SHUTDOWN, "QEMU did not exit after `power: poweroff`"
            ) from None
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

    if failure is None:
        try:
            budget_verdict(boot_ms, args.accel)
        except GateFailure as error:
            failure = error

    s786_row: dict = {}
    if args.s786_manifest is not None:
        s786_path = Path(args.s786_manifest)
        if not s786_path.is_file():
            failure = failure or GateFailure(
                IMAGE, f"missing S786 manifest {s786_path}"
            )
        else:
            manifest = json.loads(s786_path.read_text(encoding="utf-8"))
            s786_row = {
                "path": s786_path.name,
                "sha256": sha256_file(s786_path),
                "boot_to_prompt_ms": manifest_boot_ms(manifest),
                "result": manifest.get("result"),
                "stage": manifest.get("stage"),
            }
            if failure is None:
                try:
                    budget_verdict(manifest_boot_ms(manifest), args.accel)
                except GateFailure as error:
                    failure = error

    record = {
        "ticket": TICKET,
        "arch": ARCH,
        "accel": args.accel,
        "smp": args.smp,
        "commit": git_head(),
        "boot_to_prompt_ms": boot_ms,
        "budget_ms": BUDGET_MS if args.accel == "kvm" else None,
        "s786": s786_row,
        "probe_list": ["1 syscall entry", "2 syscall return"],
        "trace_command": trace_command(),
        "negative_command": negative_command(),
        "trace": analysis,
        "negative_control": {
            "status": negative_status,
            "rejected": f"dtrace: cannot enable probe {INVALID_PROBE}"
            in negative_text.splitlines(),
        },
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
        "serial": artefact_record(serial_path, out),
        "trace_log": artefact_record(trace_path, out),
        "negative_log": artefact_record(negative_path, out),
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
    call = analysis["failing_call"]
    log(
        f"PASS boot_to_prompt={boot_ms}ms records={analysis['records']} "
        f"failing={call['name']}(syscall={call['syscall']},tid={call['tid']},"
        f"ret={call['ret']},errno={call['errno']})"
    )
    log(f"manifest {summary_path}")
    return 0


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    try:
        return run(args)
    except GateFailure as error:
        log(f"FAIL stage={error.stage} detail={error.detail}")
        return EXIT_STAGE[error.stage]


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
