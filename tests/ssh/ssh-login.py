#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

"""K195 host-to-guest SSH gate (the K447 gate definition).

Run through tests/ssh/ssh-login.sh, which owns the K194 bridge up/down cycle and
needs the prebuilt release image. One boot on the tap, no hostfwd, and exactly:

  * ten consecutive `ssh raven@<guest> ls /` command sessions; each must exit 0
    within 5000 ms and return the root namespace listing;
  * a wrong-password session refused (exit 255 and `Permission denied`);
  * `ssh -tt raven@<guest> tty`, which must exit 0 and print `/dev/pts/<N>`.

Every attempt records its wall time, exit status and client log. A failure is
classified and quoted with the exact step and its evidence:

  a  banner/transport   - the client never authenticated; the banner stage failed,
  c  auth               - the password prompt was reached and refused, or the
                          wrong password was accepted,
  d  session/command    - authenticated, but the command or PTY did not complete.

Exit codes: 0 pass, 2 setup error, 10 class a, 12 class c, 13 class d.

The boot waits for `svcd: getty up` and the DHCP lease, then proves the listener
with a TCP connection: S786 starts sshd (an optional service) after the getty
prompt and suppresses its `svcd: sshd up` line, so that line cannot be the
readiness marker.
"""

from __future__ import annotations

import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
IMAGE = Path(os.environ.get("RAVEN_SSH_IMAGE", ROOT / "build" / "qtest" / "ssh-login.img"))
if not IMAGE.is_absolute():
    IMAGE = ROOT / IMAGE
RUN = ROOT / "build" / "ssh" / "login-test"
OVMF_CODE = Path(os.environ.get("RAVEN_OVMF_CODE", "/usr/share/OVMF/OVMF_CODE_4M.fd"))
OVMF_VARS = Path(os.environ.get("RAVEN_OVMF_VARS", "/usr/share/OVMF/OVMF_VARS_4M.fd"))
ASKPASS = ROOT / "tests" / "ssh" / "askpass.sh"
TAP = os.environ.get("RAVEN_QEMU_TAP", "ravendemo0")
HOST = os.environ.get("RAVEN_SSH_HOST", "10.0.2.15")
USER = os.environ.get("RAVEN_SSH_USER", "raven")
PASSWORD = os.environ.get("RAVEN_SSH_PASSWORD", "raven")
REPEAT = int(os.environ.get("RAVEN_SSH_REPEAT", "10"))
WALL_BOUND_MS = 5000.0
PTY_TIMEOUT_S = 15.0
WRONG_TIMEOUT_S = 15.0
ROOT_NAMES = (b"bin", b"dev", b"etc", b"home", b"init", b"lib", b"libexec",
              b"root", b"sbin", b"tmp", b"usr", b"var")

EXIT_PASS = 0
EXIT_SETUP = 2
EXIT_BANNER = 10
EXIT_AUTH = 12
EXIT_SESSION = 13


def log(kind: str, text: str) -> None:
    print(f"ssh-login: {kind}: {text}", flush=True)


def root_listing(out: bytes) -> bool:
    words = {word.rstrip(b"/") for word in out.split()}
    return all(name in words for name in ROOT_NAMES)


def wait_serial(path: Path, needle: bytes, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            if needle in path.read_bytes():
                return True
        except FileNotFoundError:
            pass
        time.sleep(0.2)
    return False


def qemu_boot(index: int) -> tuple[subprocess.Popen, Path]:
    RUN.mkdir(parents=True, exist_ok=True)
    vars_path = RUN / f"vars-{index}.fd"
    shutil.copyfile(OVMF_VARS, vars_path)
    serial = RUN / f"serial-{index}.log"
    serial.write_bytes(b"")
    kvm = os.environ.get("RAVEN_SSH_KVM") == "1"
    accel = ["-enable-kvm"] if kvm else []
    cpu_model = os.environ.get("RAVEN_SSH_CPU", "qemu64,+rdrand")
    cpu = ["-cpu", "host"] if kvm else ["-cpu", cpu_model]
    argv = [
        "qemu-system-x86_64", "-machine", "q35", "-m", "512M", "-smp", "4",
        *accel, *cpu,
        "-serial", f"file:{serial}", "-display", "none", "-monitor", "none",
        "-no-reboot",
        "-drive", f"if=pflash,format=raw,readonly=on,file={OVMF_CODE}",
        "-drive", f"if=pflash,format=raw,file={vars_path}",
        "-drive", f"format=raw,file={IMAGE}",
        "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
        "-nic", "none",
        "-netdev", f"tap,id=n0,ifname={TAP},script=no,downscript=no",
        "-device", "virtio-net-pci,netdev=n0,disable-legacy=on",
    ]
    child = subprocess.Popen(argv, cwd=ROOT, start_new_session=True,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if not wait_serial(serial, b"svcd: getty up", 180):
        kill(child)
        raise RuntimeError(f"guest never reached the getty prompt; serial {serial}")
    if not wait_serial(serial, f"netd: interface eth0 {HOST}/24".encode(), 30):
        kill(child)
        raise RuntimeError(f"netd never published {HOST}; serial {serial}")
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        try:
            with socket.create_connection((HOST, 22), timeout=1) as connection:
                connection.settimeout(10)
                banner = connection.recv(64)
            if banner.startswith(b"SSH-"):
                return child, serial
        except OSError:
            pass
        time.sleep(0.5)
    kill(child)
    raise RuntimeError(f"guest SSH banner never appeared on {HOST}; serial {serial}")


def kill(child: subprocess.Popen) -> None:
    try:
        os.killpg(child.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    child.wait()


def ssh_base() -> list[str]:
    return [
        "ssh",
        "-o", "StrictHostKeyChecking=no",
        "-o", "UserKnownHostsFile=/dev/null",
        "-o", "PreferredAuthentications=password",
        "-o", "PubkeyAuthentication=no",
        "-o", "ConnectTimeout=8",
        "-o", "NumberOfPasswordPrompts=1",
        f"{USER}@{HOST}",
    ]


def run_row(name: str, argv: list[str], password: str, timeout: float) -> dict:
    env = dict(os.environ)
    env["SSH_ASKPASS"] = str(ASKPASS)
    env["SSH_ASKPASS_REQUIRE"] = "force"
    env["DISPLAY"] = ":0"
    env["K434_SSH_PASSWORD"] = password
    stdout_path = RUN / f"{name}.stdout"
    stderr_path = RUN / f"{name}.stderr"
    started = time.monotonic()
    with open(stdout_path, "wb") as out_file, open(stderr_path, "wb") as err_file:
        child = subprocess.Popen(argv, cwd=ROOT, stdin=subprocess.DEVNULL,
                                 stdout=out_file, stderr=err_file, env=env,
                                 start_new_session=True)
        timed_out = False
        try:
            child.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            timed_out = True
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            child.wait()
    elapsed = (time.monotonic() - started) * 1000
    stdout = stdout_path.read_bytes()
    stderr = stderr_path.read_bytes()
    text = (stderr + stdout).decode("utf-8", "replace")
    auth = "Authenticated to " in text
    return {"exit": None if timed_out else child.returncode, "timed_out": timed_out,
            "stdout": stdout, "stderr": stderr, "wall_ms": elapsed, "auth": auth}


def client_line(result: dict) -> str:
    text = (result["stderr"] + result["stdout"]).decode("utf-8", "replace")
    for needle in ("banner exchange", "kex_exchange_identification", "Connection closed",
                   "Permission denied", "Connection timed out", "Connection refused"):
        for line in reversed(text.splitlines()):
            if needle.lower() in line.lower():
                return line.strip()
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    return lines[-1] if lines else ""


def command_attempt(index: int) -> dict:
    result = run_row(f"attempt-{index}", ssh_base() + ["ls", "/"], PASSWORD, WALL_BOUND_MS / 1000)
    ok = (not result["timed_out"] and result["exit"] == 0
          and result["wall_ms"] <= WALL_BOUND_MS and root_listing(result["stdout"]))
    result["ok"] = ok
    return result


def pty_attempt() -> dict:
    result = run_row("attempt-pty", ssh_base() + ["-tt", "tty"], PASSWORD, PTY_TIMEOUT_S)
    text = result["stdout"].decode("utf-8", "replace")
    match = re.search(r"/dev/pts/[0-9]+", text)
    result["ok"] = (not result["timed_out"] and result["exit"] == 0 and match is not None)
    result["tty"] = match.group(0) if match else ""
    return result


def wrong_password_attempt() -> dict:
    result = run_row("attempt-wrong", ssh_base() + ["ls", "/"], "wrong-password", WRONG_TIMEOUT_S)
    text = (result["stderr"] + result["stdout"]).decode("utf-8", "replace")
    refused = (not result["timed_out"] and result["exit"] == 255
               and "Permission denied" in text and not root_listing(result["stdout"]))
    result["ok"] = refused
    return result


def serial_evidence(path: Path) -> list[str]:
    try:
        text = path.read_text(errors="replace").replace("\r", "")
    except FileNotFoundError:
        return []
    wanted = ("svcd: getty up", "netd: interface eth0", "sshd",
              "svcd: all services up", "virtio-net: queue1 tx size",
              "fault-regs", "killed by page fault")
    return [line.strip() for line in text.splitlines()
            if any(needle in line for needle in wanted)]


def serial_fault(lines: list[str]) -> str | None:
    """Return the first guest child fault line, if a session died in a child."""
    for line in lines:
        if "killed by page fault" in line or "fault-regs" in line:
            return line
    return None


def classify(attempts: list[dict], pty: dict, wrong: dict) -> tuple[str, str]:
    """Return (class, human line); class is `pass`, `a`, `c` or `d`."""
    if all(item["ok"] for item in attempts) and pty["ok"] and wrong["ok"]:
        return "pass", (f"10/10 `ssh ... ls /` exit 0 within {WALL_BOUND_MS:.0f} ms, "
                        f"wrong password refused, `ssh -tt ... tty` -> {pty['tty']}")
    if not wrong["ok"]:
        if not wrong["timed_out"] and wrong["exit"] == 255 and root_listing(wrong["stdout"]):
            return "c", "the wrong password reached a shell"
        return "c", f"wrong-password check failed: exit {wrong['exit']}, {client_line(wrong)}"
    if not all(item["ok"] for item in attempts):
        failed = next(item for item in attempts if not item["ok"])
        if not failed["auth"]:
            return "a", (f"command session: exit {failed['exit']} wall={failed['wall_ms']:.0f} ms; "
                         f"{client_line(failed)}")
        return "d", (f"command session: exit {failed['exit']} wall={failed['wall_ms']:.0f} ms; "
                     f"bytes={failed['stdout'][:80]!r}; {client_line(failed)}")
    return "d", (f"PTY session: exit {pty['exit']} wall={pty['wall_ms']:.0f} ms; "
                 f"tty={pty['tty']!r}; {client_line(pty)}")


CLASS_EXIT = {"a": EXIT_BANNER, "c": EXIT_AUTH, "d": EXIT_SESSION}


def write_report(class_name: str, line: str, attempts: list[dict], pty: dict,
                 wrong: dict, serial: Path, serial_lines: list[str], fault: str | None) -> None:
    path = RUN / "classification.txt"
    with open(path, "w", encoding="utf-8") as out:
        out.write(f"result: {'PASS' if class_name == 'pass' else 'FAIL'}\n")
        out.write(f"class: {class_name}\n")
        out.write(f"line: {line}\n")
        table = " ".join(f"{index + 1}:{'ok' if item['ok'] else 'fail'}"
                        for index, item in enumerate(attempts))
        out.write(f"attempts: {table}\n")
        out.write(f"pty: {'ok' if pty['ok'] else 'fail'} tty={pty['tty'] or '-'} "
                  f"wall_ms={pty['wall_ms']:.0f} exit={pty['exit']}\n")
        out.write(f"wrong-password: {'refused' if wrong['ok'] else 'FAIL'} "
                  f"exit={wrong['exit']} wall_ms={wrong['wall_ms']:.0f}\n")
        for index, item in enumerate(attempts):
            out.write(f"attempt {index + 1}: exit={item['exit']} wall_ms={item['wall_ms']:.0f} "
                      f"timed_out={item['timed_out']} stdout={item['stdout'][:120]!r} "
                      f"client={client_line(item)!r}\n")
        out.write(f"pty client: {client_line(pty)!r}\n")
        out.write(f"wrong client: {client_line(wrong)!r}\n")
        out.write(f"serial: {serial}\n")
        for item in serial_lines[:8]:
            out.write(f"serial line: {item}\n")
        if fault:
            out.write(f"guest fault: {fault}\n")
        out.write(f"logs: {RUN}\n")


def main() -> int:
    if not IMAGE.is_file():
        log("error", f"missing {IMAGE}; build it with cargo xtask image --profile release")
        return EXIT_SETUP
    for path in (OVMF_CODE, OVMF_VARS, ASKPASS):
        if not path.is_file():
            log("error", f"missing {path}")
            return EXIT_SETUP
    RUN.mkdir(parents=True, exist_ok=True)

    child, serial = qemu_boot(1)
    try:
        attempts = []
        for index in range(REPEAT):
            result = command_attempt(index + 1)
            attempts.append(result)
            log("command", f"{index + 1}/{REPEAT} exit {result['exit']} "
                           f"{result['wall_ms']:.0f} ms"
                           f"{' TIMEOUT' if result['timed_out'] else ''}")
        pty = pty_attempt()
        log("pty", f"exit {pty['exit']} tty={pty['tty'] or '-'} {pty['wall_ms']:.0f} ms")
        wrong = wrong_password_attempt()
        log("wrong-password", f"exit {wrong['exit']} "
                              f"{'refused' if wrong['ok'] else 'FAIL'} "
                              f"{wrong['wall_ms']:.0f} ms")
    finally:
        kill(child)

    serial_lines = serial_evidence(serial)
    fault = serial_fault(serial_lines)
    class_name, line = classify(attempts, pty, wrong)
    if fault and class_name != "pass":
        line = f"{line}; guest child fault: {fault}"
    write_report(class_name, line, attempts, pty, wrong, serial, serial_lines, fault)
    log("classification", f"class {class_name}: {line}")
    for item in serial_lines[:5]:
        log("serial", item)
    if class_name == "pass":
        walls = [round(item["wall_ms"]) for item in attempts]
        log("walls", f"n={len(walls)} ms={walls}")
        log("PASS", line)
        return EXIT_PASS
    log("FAIL", f"class {class_name} ({line}); see {RUN / 'classification.txt'}")
    return CLASS_EXIT[class_name]


if __name__ == "__main__":
    try:
        sys.exit(main())
    except RuntimeError as error:
        log("FAIL", f"setup: {error}")
        sys.exit(EXIT_SETUP)
