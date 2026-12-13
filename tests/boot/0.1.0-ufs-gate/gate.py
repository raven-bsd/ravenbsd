#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""0.1.0 UFS root boot gate driver.

Boots the staged 0.1.0 UFS image under QEMU, asserts that the UFS2 root is
mounted read-write, that a marker command runs in the login session, that a
host-to-guest SSH command session succeeds and a wrong password is refused, and
that the guest powers off cleanly. The KVM `-smp 4` cell also enforces the
strict DR-72 boot budget.
"""

import argparse
import hashlib
import json
import os
import re
import select
import shutil
import socket
import subprocess
import sys
import time

import pexpect

PROFILE = "0.1.0-ufs"
OVMF_CODE = "/usr/share/OVMF/OVMF_CODE_4M.fd"
OVMF_VARS = "/usr/share/OVMF/OVMF_VARS_4M.fd"
BOOT_BUDGET_MS = 5000
SSH_USER = os.environ.get("RAVEN_SSH_USER", "raven")
SSH_PASSWORD = "raven"
SSH_MARKER = "S786-SSH-OK"
UFS_MARKER = "S786-UFS-RW-OK"

STAGES = ("image", "boot", "ufs-mount", "login", "session", "ssh", "rw-mount", "shutdown")

ANSI_CSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")
ANSI_OSC = re.compile(r"\x1b\][^\x07\x1b]*(\x07|\x1b\\)")

# A boot transcript that carries any of these is red in the current stage. The
# UFS mount errors also make a read-only-root mutation fail at `ufs-mount`.
VIOLATION = re.compile(
    r"(?i)panicked|EXCEPTION|SegmentOutsideUserRange|no UFS root device|bad superblock|fault-regs|killed by page fault"
)

# The login/getty prompts are written without a trailing newline, so a service
# line can follow on the same serial line (`login: svcd: resolvd up`). Their
# patterns must not anchor at end-of-line.
LOGIN_PROMPT = r"(?m)^login: ?"
PASSWORD_PROMPT = r"(?m)^Password: ?"
SHELL_PROMPT = r"(?m)^raven# ?"
# `sshd up` can share the newline-less `login:` prompt line (`login: svcd: sshd up`).
SSHD_UP_PROMPT = r"(?m)svcd: sshd up$"


class GateFailure(Exception):
    """A gate stage did not pass."""

    def __init__(self, stage, detail):
        super().__init__(f"{stage}: {detail}")
        self.stage = stage
        self.detail = detail


def strip_ansi(data):
    """Return serial bytes as plain text without terminal control sequences."""
    text = data.decode("utf-8", "replace")
    text = ANSI_OSC.sub("", text)
    text = ANSI_CSI.sub("", text)
    # Release images print this asynchronous diagnostic for each provider open. It can
    # split a command's own output line, so remove only that diagnostic (and its newline)
    # before matching the rendered command output.
    text = re.sub(r"vfsd: pinned path=[^\r\n]*(?:\r\n|\r|\n)", "", text)
    # A bare CR is a terminal line redraw (the 80-column prompt clear). Keep it as a
    # line boundary so `^` sees the rendered prompt; CRLF remains one newline.
    return text.replace("\r\n", "\n").replace("\r", "\n")


def violation(text):
    """Return the first forbidden serial line, or None."""
    for line in text.splitlines():
        if VIOLATION.search(line):
            return line.strip()
    return None


def smp_args(smp):
    """Return the QEMU argument pair for a strictly positive vCPU count."""
    if isinstance(smp, bool) or not isinstance(smp, int) or smp < 1:
        raise ValueError(f"invalid smp count `{smp}`")
    return ["-smp", str(smp)]


SSH_ATTEMPT_TIMEOUT_SECS = {"kvm": 15, "tcg": 180}


def ssh_attempt_timeout(accel):
    """Per-attempt host SSH timeout in seconds for one accelerator.

    TCG interprets every guest instruction, so reaching the banner from
    `sshd-session` (an 8 MiB static OpenSSH image plus the host-key load) takes
    far longer than under KVM. The KVM-sized attempt window aborts the
    connection before the banner and the gate then loops on a service that is
    only slow, so each cell uses its own measured window.
    """
    try:
        return SSH_ATTEMPT_TIMEOUT_SECS[accel]
    except KeyError:
        raise ValueError(f"unsupported accelerator `{accel}`")


def qemu_args(arch, accel, smp, esp, disk, vars_path, code_path, mutation, host_port=None):
    """Build the QEMU argv for the UFS gate.

    The UFS root is the first virtio-blk disk, so the bootstrap manifest
    (`FSD_UFS_DEVICE=block:0`, `FSD_UFS_PARTITION=1`) resolves to it; the ESP is
    attached as a plain drive, matching the in-tree ufs-server case. The host
    SSH leg uses QEMU user networking with a loopback host forward, never a tap
    device.
    """
    if arch not in ("x86_64", "aarch64"):
        raise ValueError(f"unsupported arch `{arch}`")
    if accel == "kvm":
        accel_args = ["-enable-kvm", "-cpu", "host"]
    elif accel == "tcg":
        accel_args = ["-cpu", "Nehalem,+rdrand"]
    else:
        raise ValueError(f"unsupported accelerator `{accel}`")
    if mutation not in ("none", "root-readonly"):
        raise ValueError(f"unsupported mutation `{mutation}`")
    readonly = ",readonly=on" if mutation == "root-readonly" else ""
    memory = "1024M" if accel == "tcg" else "512M"
    netdev = "user,id=n0"
    if host_port is not None:
        netdev = f"user,id=n0,hostfwd=tcp:127.0.0.1:{host_port}-:22"
    if arch == "aarch64":
        return [
            "qemu-system-aarch64", "-M", "virt,gic-version=2",
            "-accel", accel, "-cpu", "host" if accel == "kvm" else "cortex-a72",
            "-m", memory, *smp_args(smp), "-nographic",
            "-semihosting-config", "enable=on,target=native",
            "-drive", f"if=pflash,format=raw,readonly=on,file={code_path}",
            "-drive", f"if=pflash,format=raw,file={vars_path}",
            "-drive", f"format=raw,file={esp}",
            "-global", "virtio-mmio.force-legacy=false",
            "-device", "virtio-rng-device",
            "-drive", f"if=none,id=ufs,format=raw{readonly},file={disk}",
            "-device", "virtio-blk-pci,drive=ufs,disable-legacy=on",
            "-nic", "none", "-netdev", netdev,
            "-device", "virtio-net-pci,netdev=n0,disable-legacy=on",
        ]
    return [
        "qemu-system-x86_64",
        "-machine", "q35",
        "-m", memory,
        *smp_args(smp),
        *accel_args,
        "-serial", "stdio",
        "-display", "none",
        "-monitor", "none",
        "-no-reboot",
        "-drive", f"if=pflash,format=raw,readonly=on,file={code_path}",
        "-drive", f"if=pflash,format=raw,file={vars_path}",
        "-drive", f"if=none,id=ufs,format=raw{readonly},file={disk}",
        "-device", "virtio-blk-pci,drive=ufs,disable-legacy=on",
        "-drive", f"format=raw,file={esp}",
        "-netdev", netdev,
        "-device", "virtio-net-pci,netdev=n0,disable-legacy=on",
    ]


def ssh_verdict(accept_rc, accept_output, refuse_rc, refuse_output, marker):
    """Judge the accepted and refused host SSH command attempts.

    Returns None when the accepted session printed the marker and the wrong
    password was refused, otherwise the exact failure detail.
    """
    if accept_rc != 0:
        return f"correct password rejected (exit {accept_rc})"
    if marker not in accept_output:
        return f"accepted command did not print marker `{marker}`"
    if refuse_rc == 0:
        return "wrong password was accepted"
    if marker in refuse_output:
        return "wrong password printed the success marker"
    return None


def boot_budget_verdict(values_ms, budget_ms):
    """Judge every boot run against a strict budget.

    A run exactly at the budget is over it: DR-72 requires the full boot to be
    strictly under five seconds. Returns ``(ok, worst_ms, over_budget)``.
    """
    if not values_ms:
        raise ValueError("boot_budget_verdict requires at least one run")
    worst = max(values_ms)
    over = [value for value in values_ms if value >= budget_ms]
    return not over, worst, over


def pick_host_port():
    """Reserve an ephemeral loopback port for the QEMU user-net host forward."""
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def wait_ssh_banner(port, timeout, host="127.0.0.1"):
    """Wait until the host forward returns an SSH identification banner.

    A bare TCP connect is not enough: QEMU user-net accepts the host connection
    even when no guest listener exists. The banner proves sshd reached listen().
    """
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            with socket.create_connection((host, port), timeout=1) as sock:
                sock.settimeout(2)
                data = sock.recv(64)
                if data.startswith(b"SSH-"):
                    return True
        except OSError:
            pass
        time.sleep(0.1)
    return False


def host_ssh(port, password, command, timeout, connect_timeout):
    """Run one host-to-guest SSH command with password authentication.

    The host OpenSSH client is used read-only; no tap device or root privilege
    is required. ``connect_timeout`` bounds the client's own TCP connect and
    banner exchange, so it must cover the guest's instrumented startup for the
    cell. Returns ``(exit_code, output)``.
    """
    argv = [
        "ssh",
        "-p", str(port),
        "-o", "StrictHostKeyChecking=no",
        "-o", "UserKnownHostsFile=/dev/null",
        "-o", f"ConnectTimeout={connect_timeout}",
        "-o", "PreferredAuthentications=password",
        "-o", "PubkeyAuthentication=no",
        "-o", "NumberOfPasswordPrompts=1",
        "-o", "LogLevel=ERROR",
        f"{SSH_USER}@127.0.0.1",
        command,
    ]
    child = pexpect.spawn(argv[0], argv[1:], encoding="utf-8", timeout=timeout)
    output = ""
    timed_out = False
    try:
        attempts = 0
        while attempts < 2:
            index = child.expect(
                [r"(?i)password:", pexpect.EOF, pexpect.TIMEOUT], timeout=timeout
            )
            output += child.before or ""
            if index == 1:
                break
            if index == 2:
                output += "\nssh: timeout"
                timed_out = True
                break
            child.sendline(password)
            attempts += 1
    finally:
        child.close(force=timed_out)
    if child.exitstatus is not None:
        return child.exitstatus, output
    return 255, output


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def image_contains(path, marker):
    """Whether the raw root image contains the guest marker bytes."""
    if isinstance(marker, str):
        marker = marker.encode()
    with open(path, "rb") as handle:
        return marker in handle.read()


class Serial:
    """QEMU stdio serial driver with stage-tagged waits."""

    def __init__(self, process, total_timeout):
        self.process = process
        self.raw = bytearray()
        self.text = ""
        self.deadline = time.monotonic() + total_timeout

    def _drain(self):
        while True:
            ready, _, _ = select.select([self.process.stdout], [], [], 0.05)
            if not ready:
                return
            chunk = os.read(self.process.stdout.fileno(), 4096)
            if not chunk:
                return
            self.raw.extend(chunk)
            self.text = strip_ansi(bytes(self.raw))

    def expect(self, pattern, timeout, stage):
        regex = re.compile(pattern, re.MULTILINE)
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if regex.search(self.text):
                return
            if time.monotonic() > self.deadline:
                raise GateFailure(stage, "gate total timeout expired")
            self._drain()
            if regex.search(self.text):
                return
            hit = violation(self.text)
            if hit is not None:
                raise GateFailure(stage, f"forbidden serial line: {hit}")
            if self.process.poll() is not None:
                raise GateFailure(
                    stage,
                    f"QEMU exited with {self.process.returncode} before `{pattern}`",
                )
        raise GateFailure(stage, f"timeout {timeout}s waiting for `{pattern}`")

    def send(self, line):
        self.process.stdin.write((line + "\n").encode())
        self.process.stdin.flush()


def parse_args(argv):
    parser = argparse.ArgumentParser(prog="0.1.0-ufs-gate")
    parser.add_argument("--arch", required=True)
    parser.add_argument("--accel", required=True, choices=("kvm", "tcg"))
    parser.add_argument("--smp", required=True, type=int)
    parser.add_argument("--esp", required=True)
    parser.add_argument("--disk", required=True)
    parser.add_argument("--root", required=True, help="product checkout root")
    parser.add_argument("--out", required=True, help="prjmgmt evidence directory")
    parser.add_argument("--mutation", default="none", choices=("none", "root-readonly"))
    parser.add_argument("--budget-ms", type=int, default=BOOT_BUDGET_MS)
    parser.add_argument("--total-timeout", type=int, default=300)
    parser.add_argument("--ssh-timeout", type=int, default=240)
    parser.add_argument("--tag", default="", help="artifact suffix for repeated runs")
    return parser.parse_args(argv)


def artifact_suffix(args):
    suffix = f"{args.arch}-{args.accel}-smp{args.smp}"
    if args.mutation != "none":
        suffix = f"{suffix}-{args.mutation}"
    if args.tag:
        suffix = f"{suffix}-{args.tag}"
    return suffix


def run(args):
    if args.arch not in ("x86_64", "aarch64"):
        print(
            f"gate: unsupported arch `{args.arch}` (the 0.1.0 UFS profile targets x86_64)",
            file=sys.stderr,
        )
        return 2
    if args.smp < 1:
        print(f"gate: invalid smp count `{args.smp}`", file=sys.stderr)
        return 2
    if args.arch == "aarch64":
        code = os.environ.get("RAVEN_AAVMF_CODE", "/usr/share/AAVMF/AAVMF_CODE.fd")
        vars_src = os.environ.get("RAVEN_AAVMF_VARS", "/usr/share/AAVMF/AAVMF_VARS.fd")
    else:
        code = os.environ.get("RAVEN_OVMF_CODE", OVMF_CODE)
        vars_src = os.environ.get("RAVEN_OVMF_VARS", OVMF_VARS)
    for path in (args.esp, args.disk, code, vars_src):
        if not os.path.isfile(path):
            print(f"gate: missing input {path}", file=sys.stderr)
            return 2
    if args.accel == "kvm" and not os.access("/dev/kvm", os.R_OK | os.W_OK):
        print("gate: /dev/kvm is not accessible", file=sys.stderr)
        return 2

    os.makedirs(args.out, exist_ok=True)
    suffix = artifact_suffix(args)
    serial_path = os.path.join(args.out, f"serial-{suffix}.log")
    summary_path = os.path.join(args.out, f"manifest-{suffix}.json")
    vars_path = os.path.join(args.out, f"ovmf-vars-{suffix}.fd")
    shutil.copyfile(vars_src, vars_path)
    # Every cell boots a private copy of the built UFS root: the guest writes the
    # marker and leaves the filesystem dirty, and the next cell must still start
    # from the clean image produced by the builder.
    run_dir = os.path.join(args.root, "build", "s786", "gate")
    os.makedirs(run_dir, exist_ok=True)
    run_disk = os.path.join(run_dir, f"root-{suffix}.img")
    shutil.copyfile(args.disk, run_disk)

    host_port = pick_host_port()
    argv = qemu_args(
        args.arch,
        args.accel,
        args.smp,
        args.esp,
        run_disk,
        vars_path,
        code,
        args.mutation,
        host_port,
    )
    print(
        f"gate: arch={args.arch} accel={args.accel} smp={args.smp} "
        f"mutation={args.mutation} host_port={host_port}"
    )
    process = subprocess.Popen(
        argv,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        bufsize=0,
    )
    serial = Serial(process, args.total_timeout)
    started = time.monotonic()
    boot_to_prompt_ms = None
    stage = "boot"
    failure = None
    exit_code = None
    ssh_accepted = None
    ssh_refused = None
    budget_ok = None
    try:
        serial.expect(r"^RavenBSD kernel 0\.1 \(" + re.escape(args.arch) + r"\)", 240, "boot")
        stage = "ufs-mount"
        serial.expect(r"^svcd: root pivoted to UFS at /$", 180, "ufs-mount")
        stage = "login"
        serial.expect(LOGIN_PROMPT, 180, "login")
        serial.send("root")
        serial.expect(PASSWORD_PROMPT, 30, "login")
        serial.send(SSH_PASSWORD)
        stage = "session"
        serial.expect(SHELL_PROMPT, 120, "session")
        boot_to_prompt_ms = int(round((time.monotonic() - started) * 1000))
        serial.send("echo S786-SESSION-OK")
        serial.expect(r"(?m)^S786-SESSION-OK$", 30, "session")
        stage = "ssh"
        accept_rc = None
        accept_output = ""
        attempt = ssh_attempt_timeout(args.accel)
        deadline = time.monotonic() + args.ssh_timeout
        while time.monotonic() < deadline:
            accept_rc, accept_output = host_ssh(
                host_port, SSH_PASSWORD, "echo " + SSH_MARKER, attempt, attempt
            )
            if accept_rc == 0 and SSH_MARKER in accept_output:
                break
            accept_rc = None
            time.sleep(0.5)
        if accept_rc is None:
            raise GateFailure("ssh", f"sshd did not accept a command on 127.0.0.1:{host_port}")
        refuse_rc, refuse_output = host_ssh(
            host_port, "wrong-password", "echo " + SSH_MARKER, attempt, attempt
        )
        ssh_accepted = {"exit": accept_rc, "output": accept_output.strip()}
        ssh_refused = {"exit": refuse_rc, "output": refuse_output.strip()}
        detail = ssh_verdict(accept_rc, accept_output, refuse_rc, refuse_output, SSH_MARKER)
        if detail is not None:
            raise GateFailure("ssh", detail)
        stage = "rw-mount"
        serial.send("/sbin/mount")
        serial.expect(r"(?m)^ufs: on /$", 30, "rw-mount")
        serial.send(f"echo {UFS_MARKER} > /s786-rw.txt && cat /s786-rw.txt")
        serial.expect(rf"(?m)^{UFS_MARKER}$", 30, "rw-mount")
        stage = "shutdown"
        serial.send("/sbin/poweroff")
        serial.expect(r"(?m)^power: poweroff$", 120, "shutdown")
        try:
            exit_code = process.wait(timeout=60)
        except subprocess.TimeoutExpired:
            raise GateFailure("shutdown", "QEMU did not exit after `power: poweroff`")
        if exit_code != 0:
            raise GateFailure("shutdown", f"QEMU exited with {exit_code} after poweroff")
        if not image_contains(run_disk, UFS_MARKER.encode()):
            raise GateFailure("rw-mount", "marker file did not reach the UFS root image")
    except GateFailure as error:
        failure = error
        stage = error.stage
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=10)
        if os.path.exists(vars_path):
            os.remove(vars_path)

    serial._drain()
    with open(serial_path, "wb") as handle:
        handle.write(bytes(serial.raw))

    strict_budget = 10000 if args.arch == "aarch64" else args.budget_ms
    enforce_budget = args.arch == "aarch64" or (args.accel == "kvm" and args.smp == 4)
    if enforce_budget and boot_to_prompt_ms is not None:
        budget_ok, _, over = boot_budget_verdict([boot_to_prompt_ms], strict_budget)
        if not budget_ok and failure is None:
            failure = GateFailure(
                "budget",
                f"boot {boot_to_prompt_ms} ms is not strictly under {strict_budget} ms",
            )
            stage = failure.stage

    summary = {
        "profile": PROFILE,
        "arch": args.arch,
        "accel": args.accel,
        "smp": args.smp,
        "mutation": args.mutation,
        "result": "fail" if failure else "pass",
        "stage": stage if failure else None,
        "detail": failure.detail if failure else None,
        "boot_to_prompt_ms": boot_to_prompt_ms,
        "budget_ms": strict_budget if enforce_budget else None,
        "qemu_argv": argv,
        "budget_ok": budget_ok,
        "boot_to_login_seconds": (
            None if boot_to_prompt_ms is None else round(boot_to_prompt_ms / 1000.0, 1)
        ),
        "total_seconds": round(time.monotonic() - started, 1),
        "qemu_exit": exit_code,
        "host_port": host_port,
        "ssh_accepted": ssh_accepted,
        "ssh_refused": ssh_refused,
        "images": {
            "esp": {
                "path": os.path.relpath(args.esp, args.root),
                "bytes": os.path.getsize(args.esp),
                "sha256": sha256_file(args.esp),
            },
            "root": {
                "path": os.path.relpath(run_disk, args.root),
                "bytes": os.path.getsize(run_disk),
                "sha256": sha256_file(run_disk),
            },
        },
        "source_root": {
            "path": os.path.relpath(args.disk, args.root),
            "bytes": os.path.getsize(args.disk),
            "sha256": sha256_file(args.disk),
        },
        "serial": {
            "path": serial_path,
            "bytes": os.path.getsize(serial_path),
            "sha256": sha256_file(serial_path),
        },
    }
    with open(summary_path, "w", encoding="utf-8") as handle:
        json.dump(summary, handle, indent=2, sort_keys=True)
        handle.write("\n")

    if failure:
        print(f"gate: FAIL stage={failure.stage} detail={failure.detail}")
        tail = serial.text.splitlines()[-20:]
        for line in tail:
            print(f"serial: {line}")
        if args.mutation != "none":
            print(f"mutation: {args.mutation} rejected at stage={failure.stage}")
        print(f"gate: manifest {summary_path}")
        return 1
    print(
        f"gate: PASS boot_to_prompt={boot_to_prompt_ms}ms "
        f"total={summary['total_seconds']}s stages={' '.join(STAGES)}"
    )
    print(f"gate: manifest {summary_path}")
    return 0


def main(argv):
    args = parse_args(argv)
    return run(args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
