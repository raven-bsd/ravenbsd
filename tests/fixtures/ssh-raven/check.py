#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

"""K704 0.1.0-ufs unprivileged SSH remote-command gate.

Boot the persistent-UFS image, log in through the host OpenSSH client as the
unprivileged `raven` account and as `root`, and prove the remote command exit
status and the interactive PTY login. The gate never accepts a console
transcript as an SSH result and never retries a failed row.

Exit codes: 0 pass, 2 setup, 10 boot, 11 sshd, 12 raven command, 13 root
command, 14 interactive PTY.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

import pexpect

ROOT = Path(__file__).resolve().parents[3]
ASKPASS = Path(__file__).resolve().parent / "askpass.sh"
OVMF_CODE = Path(os.environ.get("RAVEN_OVMF_CODE", "/usr/share/OVMF/OVMF_CODE_4M.fd"))
OVMF_VARS = Path(os.environ.get("RAVEN_OVMF_VARS", "/usr/share/OVMF/OVMF_VARS_4M.fd"))

EXIT_PASS = 0
EXIT_SETUP = 2
EXIT_BOOT = 10
EXIT_SSHD = 11
EXIT_RAVEN = 12
EXIT_ROOT = 13
EXIT_PTY = 14

BOOT_TIMEOUT = 240
CLIENT_TIMEOUT = 60
SSHD_TIMEOUT = 120

# The UFS root payload always carries these top-level directories. The listing
# proves the remote command reached the post-pivot root, not the initfs.
ROOT_ENTRIES = ("bin/", "etc/", "home/", "root/", "sbin/", "usr/", "var/")


class GateFailure(Exception):
    def __init__(self, stage: str, detail: str) -> None:
        super().__init__(detail)
        self.stage = stage
        self.detail = detail


def log(message: str) -> None:
    print(f"ssh-raven: {message}", flush=True)


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_text(path: Path, text: str) -> None:
    path.write_text(text, encoding="utf-8", errors="replace")


def remote_status(stderr: str) -> int | None:
    """Return the remote command status OpenSSH reports with `-v`."""
    match = re.search(r"^debug1: Exit status (\d+)$", stderr, re.MULTILINE)
    return int(match.group(1)) if match else None


def root_listing(stdout: str) -> bool:
    """The command output names the UFS root's top-level directories."""
    lines = {line.strip() for line in stdout.splitlines()}
    return all(entry in lines for entry in ROOT_ENTRIES)


def shell_error(stdout: str, stderr: str) -> bool:
    """A shell or initfs spawn failure must never be accepted as a pass."""
    text = stdout + "\n" + stderr
    return bool(
        re.search(r"(?m)^rsh: ", text)
        or "initfs is not mapped" in text
        or re.search(r"(?i)command not found", text)
    )


def command_row_ok(*, rc: int, stdout: str, stderr: str, expected: int = 0) -> bool:
    """A command row passes only when the client, the server status and the
    listing agree and the shell reported no spawn failure."""
    return (
        rc == expected
        and remote_status(stderr) == expected
        and root_listing(stdout)
        and not shell_error(stdout, stderr)
    )


def pty_row_ok(*, rc: int, transcript: str) -> bool:
    """The interactive row must reach the account's home and close cleanly."""
    return rc == 0 and "/home/raven" in transcript and not shell_error(transcript, "")


def ssh_base(*, user: str, guest: str, known_hosts: Path) -> list[str]:
    return [
        "ssh",
        "-v",
        "-o", "StrictHostKeyChecking=no",
        "-o", "GlobalKnownHostsFile=/dev/null",
        "-o", f"UserKnownHostsFile={known_hosts}",
        "-o", "PreferredAuthentications=password",
        "-o", "PubkeyAuthentication=no",
        "-o", "NumberOfPasswordPrompts=1",
        "-o", "ConnectTimeout=30",
        f"{user}@{guest}",
    ]


def client_env(password: str) -> dict[str, str]:
    env = dict(os.environ)
    env.update(
        {
            "SSH_ASKPASS": str(ASKPASS),
            "SSH_ASKPASS_REQUIRE": "force",
            "DISPLAY": ":0",
            "RAVEN_SSH_PASSWORD": password,
        }
    )
    return env


def run_client(*, argv: list[str], env: dict[str, str], log_path: Path) -> tuple[int, str, str]:
    result = subprocess.run(
        argv,
        cwd=ROOT,
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=CLIENT_TIMEOUT,
        check=False,
    )
    write_text(
        log_path,
        "$ " + " ".join(argv) + "\n\nSTDOUT\n" + result.stdout + "\nSTDERR\n" + result.stderr,
    )
    return result.returncode, result.stdout, result.stderr


def qemu_argv(*, image: Path, ufs: Path, tap: str, serial: Path) -> list[str]:
    accel = ["-enable-kvm", "-cpu", "host"] if os.access(
        "/dev/kvm", os.R_OK | os.W_OK) else ["-cpu", "max"]
    return [
        "qemu-system-x86_64",
        *accel,
        "-machine", "q35",
        "-m", "4096",
        "-smp", "4",
        "-serial", f"file:{serial}",
        "-display", "none",
        "-monitor", "none",
        "-no-reboot",
        "-nic", "none",
        "-netdev", f"tap,id=n0,ifname={tap},script=no,downscript=no",
        "-device", "virtio-net-pci,netdev=n0,disable-legacy=on",
        "-drive", f"if=pflash,format=raw,readonly=on,file={OVMF_CODE}",
        "-drive", f"if=pflash,format=raw,file={image.parent / 'OVMF_VARS.fd'}",
        "-drive", f"format=raw,file={image}",
        "-drive", f"if=none,id=ufs,format=raw,file={ufs}",
        "-device", "virtio-blk-pci,drive=ufs,disable-legacy=on",
    ]


def wait_netd(serial: Path, deadline: float) -> bool:
    while time.monotonic() < deadline:
        try:
            if b"netd: interface eth0" in serial.read_bytes():
                return True
        except FileNotFoundError:
            pass
        time.sleep(0.25)
    return False


def wait_tcp(guest: str, deadline: float) -> bool:
    while time.monotonic() < deadline:
        try:
            with socket.create_connection((guest, 22), timeout=2):
                return True
        except OSError:
            time.sleep(0.5)
    return False


def serial_tail(path: Path, limit: int = 4000) -> str:
    try:
        return path.read_text(encoding="utf-8", errors="replace")[-limit:]
    except OSError:
        return ""


def display(path: Path) -> str:
    try:
        return str(path.relative_to(ROOT))
    except ValueError:
        return str(path)


def interactive_row(*, child: pexpect.spawn, log_path: Path, password: str) -> tuple[int, str]:
    """Drive the interactive `ssh -tt raven@guest` login and return (rc, transcript)."""
    kind = "start"
    with open(log_path, "w", encoding="utf-8") as logfile:
        child.logfile = logfile
        try:
            child.expect(r"(?i)password:\s*")
            child.sendline(password)
            match = child.expect(
                [r"[$#] ", r"(?i)permission denied", pexpect.EOF, pexpect.TIMEOUT],
                timeout=CLIENT_TIMEOUT,
            )
            if match == 0:
                child.sendline("pwd")
                if child.expect([r"(?m)^/home/raven\s*$", pexpect.TIMEOUT],
                                timeout=CLIENT_TIMEOUT) == 0:
                    child.sendline("exit")
                    child.expect(pexpect.EOF, timeout=CLIENT_TIMEOUT)
                    kind = "ok"
                else:
                    kind = "pwd"
            elif match == 1:
                kind = "auth"
            else:
                kind = "shell"
        except pexpect.TIMEOUT:
            kind = "timeout"
        except pexpect.EOF:
            kind = "eof"
        finally:
            child.close(force=True)
    try:
        transcript = log_path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        transcript = ""
    return (0 if kind == "ok" else 1), transcript


def gate(args: argparse.Namespace) -> int:
    evidence = args.evidence_dir
    evidence.mkdir(parents=True, exist_ok=True)
    tag = f"x86_64-{'kvm' if os.access('/dev/kvm', os.R_OK | os.W_OK) else 'tcg'}-smp4"
    serial = evidence / f"serial-{tag}.log"
    raven_log = evidence / f"client-raven-{tag}.log"
    root_log = evidence / f"client-root-{tag}.log"
    pty_log = evidence / f"client-pty-{tag}.log"
    summary_path = evidence / f"summary-{tag}.json"
    known_hosts = evidence / f"known-hosts-{tag}"
    known_hosts.unlink(missing_ok=True)

    run_dir = ROOT / "build" / "ssh-raven" / tag
    run_dir.mkdir(parents=True, exist_ok=True)
    esp = run_dir / "ssh-raven.img"
    ufs = run_dir / "0.1.0-ufs-root.img"
    shutil.copyfile(args.image, esp)
    shutil.copyfile(args.root_image, ufs)
    shutil.copyfile(OVMF_VARS, run_dir / "OVMF_VARS.fd")

    started = time.monotonic()
    child: subprocess.Popen | None = None
    stage: str | None = None
    detail = ""
    raven = {"rc": -1, "stdout": "", "stderr": ""}
    root = {"rc": -1, "stdout": "", "stderr": ""}
    pty = {"rc": -1, "transcript": ""}
    try:
        log(f"booting {tag} on tap {args.tap}, guest {args.guest}")
        child = subprocess.Popen(
            qemu_argv(image=esp, ufs=ufs, tap=args.tap, serial=serial),
            cwd=ROOT,
            start_new_session=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        if not wait_netd(serial, time.monotonic() + BOOT_TIMEOUT):
            raise GateFailure("boot", f"guest never published eth0; see {serial}")
        if not wait_tcp(args.guest, time.monotonic() + SSHD_TIMEOUT):
            raise GateFailure("sshd", f"guest port 22 never accepted; see {serial}")

        env = client_env(args.password)
        base = ssh_base(user="raven", guest=args.guest, known_hosts=known_hosts)
        rc, stdout, stderr = run_client(
            argv=base + ["/bin/ls", "/"], env=env, log_path=raven_log
        )
        raven = {"rc": rc, "stdout": stdout, "stderr": stderr}
        if not command_row_ok(rc=rc, stdout=stdout, stderr=stderr):
            raise GateFailure(
                "raven",
                f"raven remote /bin/ls / rc={rc} status={remote_status(stderr)}; see {raven_log}",
            )

        base = ssh_base(user="root", guest=args.guest, known_hosts=known_hosts)
        rc, stdout, stderr = run_client(
            argv=base + ["/bin/ls", "/"], env=env, log_path=root_log
        )
        root = {"rc": rc, "stdout": stdout, "stderr": stderr}
        if not command_row_ok(rc=rc, stdout=stdout, stderr=stderr):
            raise GateFailure(
                "root",
                f"root remote /bin/ls / rc={rc} status={remote_status(stderr)}; see {root_log}",
            )

        base = ssh_base(user="raven", guest=args.guest, known_hosts=known_hosts)
        pty_child = pexpect.spawn(
            base[0],
            base[1:] + ["-tt"],
            cwd=str(ROOT),
            encoding="utf-8",
            codec_errors="replace",
            timeout=CLIENT_TIMEOUT,
        )
        pty_child.setecho(False)
        rc, transcript = interactive_row(
            child=pty_child, log_path=pty_log, password=args.password
        )
        pty = {"rc": rc, "transcript": transcript}
        if not pty_row_ok(rc=rc, transcript=transcript):
            raise GateFailure("pty", f"interactive raven login failed rc={rc}; see {pty_log}")
    except GateFailure as failure:
        stage, detail = failure.stage, failure.detail
    finally:
        if child is not None:
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            child.wait()
        elapsed = round(time.monotonic() - started, 3)
        status = "PASS" if stage is None else f"FAIL stage={stage}"
        record = {
            "ticket": "K704-SSH-RAVEN",
            "arch": "x86_64",
            "image": display(args.image),
            "image_sha256": sha256(args.image),
            "root_image": display(args.root_image),
            "root_image_sha256": sha256(args.root_image),
            "result": "pass" if stage is None else "fail",
            "stage": stage,
            "detail": detail,
            "elapsed_seconds": elapsed,
            "load_average": list(os.getloadavg()),
            "raven": raven,
            "root": root,
            "pty": pty,
            "serial_tail": serial_tail(serial, 2000),
        }
        write_text(summary_path, json.dumps(record, indent=2, sort_keys=True) + "\n")
        hashes = []
        for path in (serial, raven_log, root_log, pty_log, summary_path):
            if path.is_file():
                hashes.append(f"{sha256(path)}  {path.name}\n")
        write_text(evidence / f"SHA256SUMS-{tag}", "".join(hashes))
        log(f"{status} elapsed={elapsed}s")
        log(f"summary: {summary_path}")
        if stage is not None:
            log(f"detail: {detail}")
    if stage is None:
        return EXIT_PASS
    return {
        "boot": EXIT_BOOT,
        "sshd": EXIT_SSHD,
        "raven": EXIT_RAVEN,
        "root": EXIT_ROOT,
        "pty": EXIT_PTY,
    }[stage]


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="K704 unprivileged SSH remote-command gate")
    parser.add_argument("--image", type=Path, required=True)
    parser.add_argument("--root-image", type=Path, required=True)
    parser.add_argument("--evidence-dir", type=Path, required=True)
    parser.add_argument("--tap", required=True)
    parser.add_argument("--guest", default="10.0.2.15")
    parser.add_argument("--password", default="raven")
    args = parser.parse_args(argv)
    for path in (args.image, args.root_image, OVMF_CODE, OVMF_VARS):
        if not path.is_file():
            log(f"FAIL setup: missing {path}")
            return EXIT_SETUP
    return gate(args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
