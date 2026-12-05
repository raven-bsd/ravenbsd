#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""S85i 0.1.0 boot-time and login gate measurement core.

Spawns one QEMU process, reads its serial stream as bytes from a Unix socket, and measures
host wall time from immediately before the spawn (QEMU start, firmware included) to the first
`login:` bytes, then completes the release root/raven login and timestamps the first `raven# `
brush prompt. The guest cannot influence the clock: only the host monotonic timer is used.

DR-72 has two limits: kernel startup under one second, and the full QEMU boot to a completed
brush login under five seconds including firmware. The kernel startup row is timed from the
loader banner (after firmware) to the kernel banner, so it measures the loader and kernel
initialisation and not the firmware. The full-boot rows are timed from QEMU start.

The QEMU argv is passed after `--`; the literal `@SERIAL@` is replaced with a Unix-socket serial
backend. The full serial stream is written to --log so a failed run keeps its evidence.

Exit codes: 0 valid run under the selected budgets; 1 invalid or over budget; 2 infrastructure.
"""

import argparse
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time

MARKER = b"login:"
PASSWORD = re.compile(rb"(?i)password:")
PROMPT = b"raven# "
LOADER_BANNER = b"loader: RavenBSD loader 0.1 ("
KERNEL_BANNER = b"RavenBSD kernel 0.1 ("
KERNEL_ID = re.compile(rb"RavenBSD kernel 0\.1 \([^)]*\) ([0-9A-Za-z_-]+) ")
BOOT_BUDGET_MS = 5000
KERNEL_BUDGET_MS = 1000
LOGIN_USER = b"root\n"
LOGIN_PASSWORD = b"raven\n"
FORBIDDEN = re.compile(rb"(?i)panic|EXCEPTION|SegmentOutsideUserRange|BadElf|Traceback")
CONNECT_SECS = 5.0


def fail(message):
    print(f"boot-gate: FAIL: {message}", file=sys.stderr)
    return 1


def statistics(values):
    """Return (min, median, max) for a nonempty integer series."""
    if not values:
        raise ValueError("no measurements")
    ordered = sorted(values)
    count = len(ordered)
    if count % 2:
        median = ordered[count // 2]
    else:
        median = (ordered[count // 2 - 1] + ordered[count // 2]) // 2
    return ordered[0], median, ordered[-1]


def budget_failures(boot_ms, complete_ms, kernel_ms, kernel_budget_ms):
    """Return the DR-72 failures for one run; an empty list is a pass."""
    failures = []
    if boot_ms >= BOOT_BUDGET_MS:
        failures.append(
            f"boot to login {boot_ms} ms >= {BOOT_BUDGET_MS} ms including firmware"
        )
    if complete_ms >= BOOT_BUDGET_MS:
        failures.append(
            f"complete login {complete_ms} ms >= {BOOT_BUDGET_MS} ms including firmware"
        )
    if kernel_budget_ms > 0 and kernel_ms >= kernel_budget_ms:
        failures.append(f"kernel startup {kernel_ms} ms >= {kernel_budget_ms} ms")
    return failures


def kernel_build_id(serial):
    """Return the kernel build id from the banner, or None when it is absent."""
    match = KERNEL_ID.search(serial)
    if match is None:
        return None
    return match.group(1).decode("ascii", "replace")


def serial_argv(argv, sock_path):
    """Replace the `@SERIAL@` placeholder with one Unix-socket value."""
    value = f"unix:{sock_path},server=on,wait=off"
    return [item.replace("@SERIAL@", value) for item in argv]


def forbidden_output(serial):
    """Return the forbidden serial match, or None when the stream is clean."""
    return FORBIDDEN.search(serial)


class Dialogue:
    """Serial login state machine: login name, password, then the brush prompt."""

    def __init__(self):
        self.data = bytearray()
        self.login_sent = False
        self.password_sent = False
        self.complete = False

    def feed(self, chunk):
        """Consume serial bytes and return the host actions they require, in order."""
        self.data.extend(chunk)
        actions = []
        if not self.login_sent and MARKER in self.data:
            self.login_sent = True
            actions.append("login")
        if self.login_sent and not self.password_sent and PASSWORD.search(self.data):
            self.password_sent = True
            actions.append("password")
        if self.login_sent and not self.complete and PROMPT in self.data:
            self.complete = True
            actions.append("complete")
        return actions


def parse_args(argv):
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--log", required=True, help="serial transcript path")
    parser.add_argument("--timeout", type=float, default=90.0, help="per-run wall-clock cap")
    parser.add_argument(
        "--kernel-budget-ms",
        type=int,
        default=KERNEL_BUDGET_MS,
        help="fail when the kernel startup takes this long; 0 reports only",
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
    log_dir = os.path.dirname(os.path.abspath(args.log))
    os.makedirs(log_dir, exist_ok=True)
    socket_dir = tempfile.mkdtemp(prefix="raven-boot-gate-")
    sock_path = os.path.join(socket_dir, "serial.sock")
    command = serial_argv(args.qemu, sock_path)

    data = bytearray()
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
        try:
            os.unlink(sock_path)
        except FileNotFoundError:
            pass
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
    if sock is None:
        stop(process)
        log.close()
        qemu_stderr.close()
        return fail("cannot connect to the QEMU serial socket (see the .qemu log)")

    loader_ns = None
    kernel_ns = None
    login_ns = None
    complete_ns = None
    dialogue = Dialogue()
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
                    reason = "QEMU exited before the login dialogue completed"
                    break
                continue
            except OSError:
                reason = "QEMU serial closed before the login dialogue completed"
                break
            if not chunk:
                reason = "QEMU serial closed before the login dialogue completed"
                break
            log.write(chunk)
            log.flush()
            data.extend(chunk)
            actions = dialogue.feed(chunk)
            seen = time.monotonic_ns()
            if loader_ns is None and LOADER_BANNER in dialogue.data:
                loader_ns = seen
            if kernel_ns is None and KERNEL_BANNER in dialogue.data:
                kernel_ns = seen
            for action in actions:
                if action == "login":
                    login_ns = seen
                    reason = "timeout before the brush prompt after login"
                    try:
                        sock.sendall(LOGIN_USER)
                    except OSError:
                        reason = "cannot send the login name to the QEMU serial socket"
                        raise
                elif action == "password":
                    try:
                        sock.sendall(LOGIN_PASSWORD)
                    except OSError:
                        reason = "cannot send the login password to the QEMU serial socket"
                        raise
                elif action == "complete":
                    complete_ns = seen
            if complete_ns is not None:
                break
    except OSError:
        pass
    finally:
        try:
            sock.close()
        except OSError:
            pass
        stop(process)
        log.close()
        qemu_stderr.close()
        try:
            os.unlink(sock_path)
        except FileNotFoundError:
            pass
        shutil.rmtree(socket_dir, ignore_errors=True)

    if loader_ns is None:
        return fail("no RavenBSD loader banner in the serial stream")
    if kernel_ns is None:
        return fail("no RavenBSD kernel banner before the login marker")
    if login_ns is None:
        return fail(reason)
    if complete_ns is None:
        return fail(reason)
    forbidden = forbidden_output(bytes(data))
    if forbidden is not None:
        return fail(
            f"forbidden serial output: {forbidden.group(0).decode('ascii', 'replace')}"
        )

    boot_ms = (login_ns - start) // 1_000_000
    complete_ms = (complete_ns - start) // 1_000_000
    kernel_ms = (kernel_ns - loader_ns) // 1_000_000
    startup_ms = (login_ns - kernel_ns) // 1_000_000
    build_id = kernel_build_id(bytes(data))
    if build_id is None:
        return fail("kernel banner carries no build id")
    print(f"boot_ms={boot_ms}")
    print(f"complete_ms={complete_ms}")
    print(f"kernel_ms={kernel_ms}")
    print(f"startup_ms={startup_ms}")
    print(f"kernel_id={build_id}")
    failures = budget_failures(boot_ms, complete_ms, kernel_ms, args.kernel_budget_ms)
    for failure in failures:
        print(f"boot-gate: FAIL: {failure}", file=sys.stderr)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
