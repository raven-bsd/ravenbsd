#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""S806 aarch64 boot-time capture.

Spawns one QEMU process on a Unix-socket serial backend and measures, on the host monotonic
clock, the boot markers the S806 contract names: loader banner, kernel banner, `login:`, the
password challenge, the welcome banner and the first `raven# ` brush prompt. It also writes a
line-arrival transcript so every guest `boot-stage:` line is tied to a host timestamp.

Exit codes: 0 the brush prompt was reached; 1 the dialogue timed out or QEMU failed; 2 usage.
"""

import argparse
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time

LOADER = b"loader: RavenBSD loader 0.1 ("
KERNEL = b"RavenBSD kernel 0.1 ("
LOGIN = b"login:"
PASSWORD = re.compile(rb"(?i)password:")
WELCOME = b"Welcome to the RavenBSD console."
PROMPT = b"raven# "
KERNEL_ID = re.compile(rb"RavenBSD kernel 0\.1 \([^)]*\) ([0-9A-Za-z_-]+) ")
FORBIDDEN = re.compile(rb"(?i)panic|EXCEPTION|SegmentOutsideUserRange|BadElf|Traceback")
LOGIN_USER = b"root\n"
LOGIN_PASSWORD = b"raven\n"
CONNECT_SECS = 5.0


def fail(message):
    print(f"aarch64-boot-time: {message}", file=sys.stderr)
    return 1


def parse_args(argv):
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--log", required=True, help="raw serial transcript")
    parser.add_argument("--lines", required=True, help="host-timestamped line transcript")
    parser.add_argument("--timeout", type=float, default=120.0, help="per-run wall-clock cap")
    parser.add_argument(
        "--stop-after-kernel",
        action="store_true",
        help="stop and report after the kernel banner (loader/kernel probe, no userland)",
    )
    parser.add_argument("qemu", nargs=argparse.REMAINDER, help="QEMU argv after --")
    args = parser.parse_args(argv)
    if args.qemu and args.qemu[0] == "--":
        args.qemu = args.qemu[1:]
    if not args.qemu:
        parser.error("missing QEMU argv after --")
    if args.timeout <= 0:
        parser.error("--timeout must be positive")
    return args


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def main(argv):
    args = parse_args(argv)
    for path in (args.log, args.lines):
        directory = os.path.dirname(os.path.abspath(path))
        os.makedirs(directory, exist_ok=True)
    socket_dir = tempfile.mkdtemp(prefix="raven-aarch64-boot-time-")
    sock_path = os.path.join(socket_dir, "serial.sock")
    command = [item.replace("@SERIAL@", f"unix:{sock_path},server=on,wait=off") for item in args.qemu]
    qemu_stderr = open(args.log + ".qemu", "wb")
    start = time.monotonic_ns()
    try:
        process = subprocess.Popen(
            command,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=qemu_stderr,
        )
    except OSError as error:
        qemu_stderr.close()
        shutil.rmtree(socket_dir, ignore_errors=True)
        return fail(f"cannot start QEMU: {error}")

    sock = None
    connect_deadline = time.monotonic() + CONNECT_SECS
    while time.monotonic() < connect_deadline:
        try:
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            sock.connect(sock_path)
            break
        except OSError:
            sock = None
            if process.poll() is not None:
                break
            time.sleep(0.005)
    log = open(args.log, "wb")
    lines = open(args.lines, "w", encoding="utf-8")
    if sock is None:
        stop(process)
        log.close()
        lines.close()
        qemu_stderr.close()
        return fail("cannot connect to the QEMU serial socket (see the .qemu log)")

    data = bytearray()
    pending = bytearray()
    marks = {"loader_ms": None, "kernel_ms": None, "login_ms": None, "welcome_ms": None,
             "complete_ms": None}
    login_sent = False
    password_sent = False
    reason = "timeout before the login marker"
    sock.settimeout(0.02)
    deadline = start + int(args.timeout * 1_000_000_000)
    try:
        while True:
            now = time.monotonic_ns()
            if now >= deadline:
                break
            try:
                chunk = sock.recv(65536)
            except socket.timeout:
                if process.poll() is not None:
                    reason = "QEMU exited before the brush prompt"
                    break
                continue
            except OSError:
                reason = "QEMU serial closed before the brush prompt"
                break
            if not chunk:
                reason = "QEMU serial closed before the brush prompt"
                break
            log.write(chunk)
            log.flush()
            data.extend(chunk)
            elapsed_ms = (now - start) // 1_000_000
            pending.extend(chunk)
            while b"\n" in pending:
                line, _, rest = pending.partition(b"\n")
                pending = bytearray(rest)
                lines.write(f"{elapsed_ms}\t{line.decode('utf-8', 'replace').rstrip()}\n")
            seen = time.monotonic_ns()
            if marks["loader_ms"] is None and LOADER in data:
                marks["loader_ms"] = (seen - start) // 1_000_000
            if marks["kernel_ms"] is None and KERNEL in data:
                marks["kernel_ms"] = (seen - start) // 1_000_000
                if args.stop_after_kernel:
                    break
            if not login_sent and LOGIN in data:
                login_sent = True
                marks["login_ms"] = (seen - start) // 1_000_000
                reason = "timeout before the brush prompt after login"
                try:
                    sock.sendall(LOGIN_USER)
                except OSError:
                    reason = "cannot send the login name to the serial socket"
                    break
            if login_sent and not password_sent and PASSWORD.search(data):
                password_sent = True
                try:
                    sock.sendall(LOGIN_PASSWORD)
                except OSError:
                    reason = "cannot send the login password to the serial socket"
                    break
            if password_sent and marks["welcome_ms"] is None and WELCOME in data:
                marks["welcome_ms"] = (seen - start) // 1_000_000
            if login_sent and marks["complete_ms"] is None and PROMPT in data:
                marks["complete_ms"] = (seen - start) // 1_000_000
                break
    finally:
        try:
            sock.close()
        except OSError:
            pass
        stop(process)
        log.close()
        lines.close()
        qemu_stderr.close()
        try:
            os.unlink(sock_path)
        except FileNotFoundError:
            pass
        shutil.rmtree(socket_dir, ignore_errors=True)

    if marks["loader_ms"] is None:
        return fail("no RavenBSD loader banner in the serial stream")
    if marks["kernel_ms"] is None:
        return fail("no RavenBSD kernel banner in the serial stream")
    match = KERNEL_ID.search(bytes(data))
    if args.stop_after_kernel:
        result = {
            "loader_ms": marks["loader_ms"],
            "kernel_boot_ms": marks["kernel_ms"] - marks["loader_ms"],
            "kernel_ms": marks["kernel_ms"],
            "kernel_id": match.group(1).decode("ascii", "replace") if match else None,
        }
        print(json.dumps(result, sort_keys=True))
        return 0
    if marks["login_ms"] is None:
        return fail(reason)
    if marks["complete_ms"] is None:
        return fail(reason)
    forbidden = FORBIDDEN.search(bytes(data))
    if forbidden is not None:
        return fail(f"forbidden serial output: {forbidden.group(0).decode('ascii', 'replace')}")
    result = {
        "loader_ms": marks["loader_ms"],
        "kernel_boot_ms": marks["kernel_ms"] - marks["loader_ms"],
        "kernel_ms": marks["kernel_ms"],
        "login_ms": marks["login_ms"],
        "one_shot_ms": marks["login_ms"] - marks["kernel_ms"],
        "welcome_ms": marks["welcome_ms"],
        "complete_ms": marks["complete_ms"],
        "login_to_prompt_ms": marks["complete_ms"] - marks["login_ms"],
        "kernel_id": match.group(1).decode("ascii", "replace") if match else None,
    }
    print(json.dumps(result, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
