#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Capture one aarch64 getty/login/brush boot for the S804 DTrace chain.

The S802 `measure.py` sends the user as soon as `login:` appears. The S804 collector
starts as an optional service just after getty, so this driver waits for the collector's
`armed` line before it sends the user; the login prompt itself is already on the
console and is not consumed by waiting. A trace-off cell sets `--require` empty and
sends the user immediately, matching the S802 capture.

The typed password is redacted from both the raw log and the transcript. The stream is
bounded by `--timeout`; a timeout is a captured outcome, not an infrastructure error.

The QEMU argv follows `--`; the literal `@SERIAL@` is replaced with a Unix-socket
serial backend.

Exit codes: 0 a transcript was captured (the boot may still have failed); 2 usage or
infrastructure error.
"""

import argparse
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

import measure  # noqa: E402  (the S802 capture helpers live one directory up)

LOGIN_MARKER = b"login:"
PASSWORD_MARKER = b"password:"
PROMPT = b"raven# "


def parse_args(argv):
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--log", required=True, help="raw serial transcript path")
    parser.add_argument("--transcript", required=True, help="timestamped JSONL path")
    parser.add_argument("--timeout", type=float, default=90.0, help="per-run wall cap")
    parser.add_argument("--login-user", default="root")
    parser.add_argument("--login-password", default="raven")
    parser.add_argument("--require", default="", help="wait for this line before the user")
    parser.add_argument("--stop", default="", help="stop when this line is seen")
    parser.add_argument("qemu", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)
    if args.qemu and args.qemu[0] == "--":
        args.qemu = args.qemu[1:]
    if not args.qemu:
        parser.error("missing QEMU argv after --")
    if args.timeout <= 0:
        parser.error("--timeout must be positive")
    return args


class Dialogue:
    """Block the user until the collector is armed, then drive getty and login."""

    def __init__(self, require, stop):
        self.require = require.encode()
        self.stop = stop
        self.data = bytearray()
        self.armed = not self.require
        self.login_seen = False
        self.login_sent = False
        self.password_sent = False
        self.stop_seen = False

    def feed(self, chunk, seen_line):
        self.data.extend(chunk)
        actions = []
        if LOGIN_MARKER in self.data:
            self.login_seen = True
        if not self.armed and self.require in self.data:
            self.armed = True
            actions.append("armed")
        if self.stop and seen_line and self.stop in seen_line:
            self.stop_seen = True
        if self.armed and self.login_seen and not self.login_sent:
            self.login_sent = True
            actions.append("login")
        if (
            self.login_sent
            and not self.password_sent
            and PASSWORD_MARKER in bytes(self.data).lower()
        ):
            self.password_sent = True
            actions.append("password")
        return actions


def main(argv):
    args = parse_args(argv)
    for path in (args.log, args.transcript):
        parent = os.path.dirname(os.path.abspath(path))
        os.makedirs(parent, exist_ok=True)
    socket_dir = tempfile.mkdtemp(prefix="raven-s804-dtrace-")
    sock_path = os.path.join(socket_dir, "serial.sock")
    command = measure.serial_argv(args.qemu, sock_path)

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
        print("s804-measure: cannot start QEMU: %s" % error, file=sys.stderr)
        return 2

    sock = None
    connect_deadline = time.monotonic() + measure.CONNECT_SECS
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
    if sock is None:
        measure.stop(process)
        qemu_stderr.close()
        shutil.rmtree(socket_dir, ignore_errors=True)
        print("s804-measure: cannot connect to the QEMU serial socket", file=sys.stderr)
        return 2

    dialogue = Dialogue(args.require, args.stop)
    buffer = b""
    transcript = open(args.transcript, "w", encoding="utf-8")
    raw_log = open(args.log, "w", encoding="utf-8", errors="replace")
    lines = 0

    def emit(raw, when_ns):
        nonlocal lines
        text = measure.redact(measure.decode(raw), args.login_password)
        transcript.write(
            json.dumps({"t_ns": max(0, when_ns - start), "line": text}) + "\n"
        )
        raw_log.write(text + "\n")
        lines += 1
        return text

    sock.settimeout(0.02)
    deadline = start + int(args.timeout * 1_000_000_000)
    try:
        while True:
            now = time.monotonic_ns()
            if now >= deadline or dialogue.stop_seen:
                break
            try:
                chunk = sock.recv(65536)
            except socket.timeout:
                if process.poll() is not None:
                    break
                continue
            except OSError:
                break
            if not chunk:
                break
            buffer += chunk
            seen = time.monotonic_ns()
            last_line = None
            while b"\n" in buffer:
                raw, buffer = buffer.split(b"\n", 1)
                last_line = emit(raw, seen)
                if args.stop and args.stop in last_line:
                    dialogue.stop_seen = True
            for action in dialogue.feed(chunk, last_line):
                try:
                    if action == "login":
                        sock.sendall((args.login_user + "\n").encode("ascii"))
                    elif action == "password":
                        sock.sendall((args.login_password + "\n").encode("ascii"))
                except OSError:
                    break
        if buffer:
            emit(buffer, time.monotonic_ns())
        transcript.write(json.dumps({"t_ns": max(0, time.monotonic_ns() - start), "line": ""}) + "\n")
    finally:
        try:
            sock.close()
        except OSError:
            pass
        measure.stop(process)
        transcript.close()
        raw_log.close()
        qemu_stderr.close()
        try:
            os.unlink(sock_path)
        except FileNotFoundError:
            pass
        shutil.rmtree(socket_dir, ignore_errors=True)

    if lines == 0:
        print("s804-measure: no serial lines captured", file=sys.stderr)
        return 2
    print(
        "s804-measure: captured lines=%d armed=%s prompt=%s"
        % (lines, dialogue.armed, PROMPT in dialogue.data)
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
