#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""K432 full-stack SSH trace driver.

One boot, one attempt.  The guest runs the release OpenSSH binaries unmodified;
a second sshd on port 2222 is started from the console with ``-o LogLevel=DEBUG3``
so its packet send/receive types are visible.  The host client runs ``ssh -vvv``
under ``strace`` so every read/write return is recorded.  The test image enables
the existing netd ``tx-debug`` per-write line, and QEMU's virtio trace records
the device queue notify/pop/fill/flush/notify events.

The output is a set of raw logs under build/ssh/trace/ and a timeline.json built
by tests/ssh/trace/timeline.py.  This is test tooling: no product file changes.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
OUT = ROOT / "build" / "ssh" / "trace"
IMAGE = Path(os.environ.get("RAVEN_K432_IMAGE", OUT / "k432.img"))
BRIDGE = "ravenbr432"
TAP = "ravetr432"
HOST_IP = "10.43.2.2"
GUEST = "10.43.2.15"
PORT = int(os.environ.get("RAVEN_K432_PORT", "22"))
SERVICE = os.environ.get("RAVEN_K432_SERVICE", "sshd")
SERVER_LOG = os.environ.get("RAVEN_K432_SERVER_LOG", "/tmp/sshd.log")
OVMF_CODE = Path(os.environ.get("RAVEN_OVMF_CODE", "/usr/share/OVMF/OVMF_CODE_4M.fd"))
OVMF_VARS = Path(os.environ.get("RAVEN_OVMF_VARS", "/usr/share/OVMF/OVMF_VARS_4M.fd"))
ASKPASS = ROOT / "tests" / "ssh" / "askpass.sh"

SUDO: list[str] = []


def log(kind: str, text: str) -> None:
    print(f"k432-trace: {kind}: {text}", flush=True)


def run(argv: list[str], timeout: int, check: bool = True) -> subprocess.CompletedProcess:
    result = subprocess.run(argv, cwd=ROOT, timeout=timeout, text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    if check and result.returncode != 0:
        raise RuntimeError(f"{' '.join(argv)}: exit {result.returncode}: {result.stdout.strip()}")
    return result


def privileged(argv: list[str], timeout: int, check: bool = True) -> subprocess.CompletedProcess:
    return run([*SUDO, *argv], timeout, check)


def network_down() -> None:
    privileged(["ip", "link", "del", TAP], 10, check=False)
    privileged(["ip", "link", "del", BRIDGE], 10, check=False)


def network_up() -> None:
    if os.geteuid() != 0:
        probe = subprocess.run(["sudo", "-n", "true"], timeout=10,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if probe.returncode != 0:
            raise RuntimeError("passwordless sudo is required for the trace bridge")
        SUDO[:] = ["sudo", "-n"]
    network_down()
    privileged(["ip", "link", "add", BRIDGE, "type", "bridge"], 10)
    privileged(["ip", "link", "set", BRIDGE, "up"], 10)
    privileged(["ip", "addr", "add", f"{HOST_IP}/24", "dev", BRIDGE], 10)
    privileged(["ip", "tuntap", "add", "dev", TAP, "mode", "tap", "user", os.environ.get("USER", "")], 10)
    privileged(["ip", "link", "set", TAP, "master", BRIDGE], 10)
    privileged(["ip", "link", "set", TAP, "up"], 10)


class Console:
    """Timestamped serial console reader."""

    def __init__(self, sock: socket.socket, path: Path) -> None:
        self.sock = sock
        self.lines: list[tuple[float, str]] = []
        self.partial = ""
        self.lock = threading.Lock()
        self.file = open(path, "w", encoding="utf-8")
        self.thread = threading.Thread(target=self._read, daemon=True)

    def start(self) -> None:
        self.thread.start()

    def _read(self) -> None:
        buffer = b""
        while True:
            try:
                data = self.sock.recv(4096)
            except OSError:
                break
            if not data:
                break
            buffer += data
            with self.lock:
                while b"\n" in buffer:
                    raw, buffer = buffer.split(b"\n", 1)
                    line = raw.decode("utf-8", "replace").rstrip("\r")
                    stamp = time.time()
                    self.lines.append((stamp, line))
                    self.file.write(f"{stamp:.6f} {line}\n")
                    self.file.flush()
                self.partial = buffer.decode("utf-8", "replace").rstrip("\r")

    def send(self, text: str) -> None:
        self.sock.sendall(text.encode() + b"\n")

    def wait(self, needle: str, timeout: float, start: int = 0) -> tuple[int, str] | None:
        deadline = time.monotonic() + timeout
        lowered = needle.lower()
        while time.monotonic() < deadline:
            with self.lock:
                for index in range(start, len(self.lines)):
                    if lowered in self.lines[index][1].lower():
                        return index, self.lines[index][1]
                if lowered in self.partial.lower():
                    return len(self.lines), self.partial
            time.sleep(0.1)
        return None

    def wait_service(self, name: str, timeout: float) -> tuple[int, str] | None:
        deadline = time.monotonic() + timeout
        ansi = re.compile(r"\x1b\[[0-9;]*m")
        pattern = re.compile(r"\b" + re.escape(name) + r"\b.*\bok\b")
        while time.monotonic() < deadline:
            with self.lock:
                for index, (_, line) in enumerate(self.lines):
                    if pattern.search(ansi.sub("", line)):
                        return index, line
            time.sleep(0.1)
        return None

    def marker(self, name: str) -> int | None:
        half = len(name) // 2
        self.send(f"M={name[:half]}; echo ${{M}}{name[half:]}")
        found = self.wait(name, 15)
        return found[0] if found else None

    def capture(self, command: str, marker: str, timeout: float = 20) -> list[str]:
        start = len(self.lines)
        self.send(command)
        half = len(marker) // 2
        self.send(f"M={marker[:half]}; echo ${{M}}{marker[half:]}")
        if self.wait(marker, timeout) is None:
            return []
        with self.lock:
            return [line for _, line in self.lines[start:]]


def wait_tcp(host: str, port: int, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            with socket.create_connection((host, port), timeout=2):
                return True
        except OSError:
            time.sleep(0.5)
    return False


def connect_serial(path: Path, timeout: float = 15) -> socket.socket:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            sock.connect(str(path))
            return sock
        except OSError:
            sock.close()
            time.sleep(0.1)
    raise RuntimeError(f"serial socket did not accept a client: {path}")


def qemu_start(vars_path: Path, serial_sock: Path, log_path: Path, trace_path: Path):
    argv = [
        "qemu-system-x86_64", "-machine", "q35", "-m", "512M", "-smp", "4",
        "-serial", f"unix:{serial_sock},server=on,wait=on",
        "-display", "none", "-monitor", "none", "-no-reboot", "-snapshot",
        "-drive", f"if=pflash,format=raw,readonly=on,file={OVMF_CODE}",
        "-drive", f"if=pflash,format=raw,file={vars_path}",
        "-drive", f"format=raw,file={IMAGE}",
        "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
        "-nic", "none",
        "-netdev", f"tap,id=n0,ifname={TAP},script=no,downscript=no",
        "-device", "virtio-net-pci,netdev=n0,disable-legacy=on",
        "-trace", "enable=virtio_queue_notify",
        "-trace", "enable=virtqueue_pop",
        "-trace", "enable=virtqueue_fill",
        "-trace", "enable=virtqueue_flush",
        "-trace", "enable=virtio_notify",
        "-trace", f"file={trace_path}",
    ]
    handle = open(log_path, "wb")
    process = subprocess.Popen(argv, cwd=ROOT, stdout=handle, stderr=subprocess.STDOUT)
    return process, handle


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def main() -> int:
    if not IMAGE.is_file():
        log("error", f"missing {IMAGE}; run tests/ssh/trace/build.sh")
        return 2
    for path in (OVMF_CODE, OVMF_VARS):
        if not path.is_file():
            log("error", f"missing firmware {path}")
            return 2
    OUT.mkdir(parents=True, exist_ok=True)
    for name in ("serial.log", "qemu-trace.log", "qemu.log", "host-client.log",
                 "host-client.stdout", "guest-sshd.log", "host.strace",
                 "timeline.json", "run.json"):
        (OUT / name).unlink(missing_ok=True)
    serial_sock = OUT / "serial.sock"
    serial_sock.unlink(missing_ok=True)
    vars_path = OUT / "vars.fd"
    shutil.copyfile(OVMF_VARS, vars_path)

    process = None
    qemu_handle = None
    console = None
    started = time.monotonic()
    summary: dict = {"image": str(IMAGE), "image_sha256": sha256(IMAGE),
                     "head": run(["git", "rev-parse", "HEAD"], 10).stdout.strip(),
                     "host": HOST_IP, "guest": GUEST, "port": PORT}
    try:
        network_up()
        log("network", f"{BRIDGE}={HOST_IP}/24 {TAP}")
        process, qemu_handle = qemu_start(vars_path, serial_sock,
                                          OUT / "qemu.log", OUT / "qemu-trace.log")
        sock = connect_serial(serial_sock)
        console = Console(sock, OUT / "serial.log")
        console.start()

        if console.wait("svcd: getty up", 180) is None:
            raise RuntimeError("guest never reached the getty prompt")
        if console.wait("netd: interface eth0", 60) is None:
            raise RuntimeError("netd never published the static address")
        log("boot", "getty up, netd address published")
        if console.wait("login:", 120) is None:
            raise RuntimeError("no login prompt")
        console.send("root")
        if console.wait("assword:", 30) is None:
            raise RuntimeError("no password prompt")
        console.send("raven")
        if console.wait("raven# ", 120) is None:
            raise RuntimeError("root console login failed")
        log("console", "root login")

        if console.wait_service(SERVICE, 60) is None:
            raise RuntimeError(f"{SERVICE} service did not report ready")
        if not wait_tcp(GUEST, PORT, 60):
            raise RuntimeError(f"guest listener did not accept on {GUEST}:{PORT}")
        log("sshd", f"debug listener ready on {GUEST}:{PORT}")

        begin = console.marker("K432-TRACE-BEGIN")
        if begin is None:
            raise RuntimeError("trace begin marker not seen")
        env = dict(os.environ)
        env.update({"SSH_ASKPASS": str(ASKPASS), "SSH_ASKPASS_REQUIRE": "force",
                    "DISPLAY": ":0", "K434_SSH_PASSWORD": "raven"})
        client = [
            "strace", "-f", "-ttt", "-T", "-s", "4096", "-x",
            "-e", "trace=read,write,poll,ppoll", "-o", str(OUT / "host.strace"),
            "ssh", "-vvv", "-p", str(PORT),
            "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
            "-o", "PreferredAuthentications=password", "-o", "PubkeyAuthentication=no",
            "-o", "ConnectTimeout=10", "-o", "NumberOfPasswordPrompts=1",
            f"raven@{GUEST}", "echo K432-CONFIRM-OK",
        ]
        client_started = time.monotonic()
        with open(OUT / "host-client.stdout", "wb") as out_file, \
                open(OUT / "host-client.log", "wb") as err_file:
            try:
                result = subprocess.run(client, cwd=ROOT, env=env, stdin=subprocess.DEVNULL,
                                        stdout=out_file, stderr=err_file, timeout=90)
                client_code = result.returncode
                timed_out = False
            except subprocess.TimeoutExpired:
                client_code = None
                timed_out = True
        summary["client_exit"] = client_code
        summary["client_timed_out"] = timed_out
        summary["client_wall_s"] = round(time.monotonic() - client_started, 3)
        log("client", f"exit={client_code} timed_out={timed_out} "
                      f"wall={summary['client_wall_s']}s")
        if client_code != 0:
            ansi = re.compile(r"\x1b\[[0-9;]*m")
            for line in console.capture(f"tail -n 80 {SERVER_LOG}", "K432-DIAG-END", 20):
                clean = ansi.sub("", line).strip()
                if clean:
                    log("diag", clean[:240])

        if console.marker("K432-TRACE-END") is None:
            raise RuntimeError("trace end marker not seen")

        # Fetch the guest DEBUG3 log over a second SSH session.  Reading it on
        # the console crashes the interactive shell on this build; the SSH exec
        # path returns the file bytes without touching the console reader.
        fetch_command = f"tail -n 500 {SERVER_LOG}"
        fetch = ["ssh", "-p", str(PORT),
                 "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
                 "-o", "PreferredAuthentications=password", "-o", "PubkeyAuthentication=no",
                 "-o", "ConnectTimeout=10", "-o", "NumberOfPasswordPrompts=1",
                 f"root@{GUEST}", fetch_command]
        with open(OUT / "guest-sshd.log", "wb") as out_file, \
                open(OUT / "guest-sshd.stderr", "wb") as err_file:
            try:
                fetched = subprocess.run(fetch, cwd=ROOT, env=env, stdin=subprocess.DEVNULL,
                                         stdout=out_file, stderr=err_file, timeout=30)
                fetch_code = fetched.returncode
            except subprocess.TimeoutExpired:
                fetch_code = None
        summary["sshd_log_fetch_exit"] = fetch_code
        server_lines = (OUT / "guest-sshd.log").read_text(errors="replace").splitlines()
        log("sshd-log", f"fetch_exit={fetch_code} lines={len(server_lines)}")

        summary["elapsed_s"] = round(time.monotonic() - started, 3)
        (OUT / "run.json").write_text(json.dumps(summary, indent=2) + "\n",
                                      encoding="utf-8")
        print(json.dumps(summary, indent=2))
        return 0
    finally:
        if console is not None:
            console.file.close()
        if process is not None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=10)
        if qemu_handle is not None:
            qemu_handle.close()
        serial_sock.unlink(missing_ok=True)
        network_down()


if __name__ == "__main__":
    sys.exit(main())
