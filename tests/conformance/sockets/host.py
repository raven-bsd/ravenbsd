#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""S174 host peer: drive the guest socket conformance rows."""

from __future__ import annotations

import argparse
import re
import select
import socket
import struct
import sys
import time


def log(message: str) -> None:
    print(f"socket-conformance: {message}", flush=True)


def parse_usernet(text: str) -> dict[int, int]:
    """Map guest port 23100 to the ephemeral host port QEMU chose."""
    ports: dict[int, int] = {}
    pattern = re.compile(
        r"TCP\[HOST_FORWARD\]\s+\d+\s+\S+\s+(\d+)\s+\S+\s+(\d+)"
    )
    for line in text.splitlines():
        match = pattern.search(line)
        if match is None:
            continue
        host_port = int(match.group(1))
        guest_port = int(match.group(2))
        if guest_port == 23100:
            ports[guest_port] = host_port
    return ports


def discover_ports(path: str, deadline: float) -> dict[int, int]:
    """Read QEMU's `info usernet` until the 23100 forward is known."""
    last = "monitor socket did not appear"
    while time.monotonic() < deadline:
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as monitor:
                remaining = max(0.1, deadline - time.monotonic())
                monitor.settimeout(min(2.0, remaining))
                monitor.connect(path)
                monitor.sendall(b"info usernet\n")
                data = b""
                read_deadline = min(deadline, time.monotonic() + 2.0)
                while time.monotonic() < read_deadline:
                    try:
                        chunk = monitor.recv(4096)
                    except socket.timeout:
                        break
                    if not chunk:
                        break
                    data += chunk
                    ports = parse_usernet(data.decode(errors="replace"))
                    if 23100 in ports:
                        return ports
            last = f"incomplete forwarding table: {parse_usernet(data.decode(errors='replace'))!r}"
        except OSError as error:
            last = str(error)
        time.sleep(0.1)
    raise RuntimeError(f"QEMU monitor {path}: {last}")


def connect(host: str, port: int) -> socket.socket:
    deadline = time.monotonic() + 10.0
    while time.monotonic() < deadline:
        try:
            return socket.create_connection((host, port), timeout=2.0)
        except OSError:
            time.sleep(0.1)
    raise RuntimeError("guest listener did not appear")


def read_eof(stream: socket.socket) -> bytes:
    data = bytearray()
    while True:
        chunk = stream.recv(64)
        if not chunk:
            return bytes(data)
        data += chunk


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=23100)
    parser.add_argument("--monitor", default="")
    parser.add_argument("--result", required=True)
    parser.add_argument("--log", default="")
    args = parser.parse_args()
    rows: list[str] = []
    try:
        if args.monitor:
            # The monitor appears only after the qtest image build. Under host load that
            # build measured 290 s, so the window must cover the case budget, not the
            # quiet-host boot time.
            args.port = discover_ports(
                args.monitor, time.monotonic() + 600.0
            )[23100]
        # The one-shot guest service starts before netd finishes the 10.0.2.15 lease;
        # wait for the boot to settle so the first hostfwd connection reaches the listener.
        # TCG boot to the netd NIC attach measures over 8 s on a loaded host; a retry that
        # races the attach leaves aborted connections in the accept queue.
        time.sleep(20.0)
        # Row 1: accept/getpeername. The guest acks after reading the row, so a
        # connection made before the service/listener is ready is retried instead
        # of being mistaken for the next row.
        accepted = False
        for _ in range(300):
            try:
                stream = connect(args.host, args.port)
                stream.settimeout(5.0)
                local = stream.getsockname()[1]
                stream.sendall(struct.pack("!BHH", 1, local, 0))
                ack = stream.recv(1)
                stream.close()
                if ack == b"\x5a":
                    rows.append(f"accept peer_port={local}")
                    accepted = True
                    break
            except OSError:
                pass
            time.sleep(0.1)
        if not accepted:
            raise RuntimeError("guest listener did not ack the accept row")
        # Let the guest drain the aborted boot probes before the next row connects.
        time.sleep(1.0)
        # Row 3: the guest shuts down its write side; we send PONG after its FIN.
        with connect(args.host, args.port) as stream:
            stream.settimeout(10.0)
            stream.sendall(b"\x03PING")
            if read_eof(stream) != b"":
                raise RuntimeError("guest FIN was not clean")
            stream.sendall(b"PONG")
            read_eof(stream)
            rows.append("shutdown FIN then PONG")
        # Row 6: guest-initiated half-close. The host shuts down its write side, the guest
        # reads EOF, writes HALFACK, drains it and sends FIN. The host must read HALFACK, then
        # EOF and HUP, with no RST; no SO_LINGER is used.
        try:
            with connect(args.host, args.port) as stream:
                stream.settimeout(10.0)
                stream.sendall(b"\x06DATA")
                stream.shutdown(socket.SHUT_WR)
                ack = bytearray()
                while len(ack) < 7:
                    chunk = stream.recv(7 - len(ack))
                    if not chunk:
                        raise OSError("eof before HALFACK")
                    ack += chunk
                if ack != b"HALFACK":
                    raise OSError(f"half ack {bytes(ack)!r}")
                tail = stream.recv(1)
                if tail != b"":
                    raise OSError(f"half tail {tail!r}")
                poller = select.poll()
                poller.register(stream, select.POLLIN | select.POLLHUP)
                events = poller.poll(5000)
                if not events or not (events[0][1] & select.POLLHUP):
                    rows.append("half FAIL no POLLHUP")
                else:
                    rows.append("half HALFACK, EOF, POLLHUP, no RST")
        except ConnectionResetError:
            rows.append("half FAIL RST")
        except OSError as error:
            rows.append(f"half error={error}")
        # Row 7: shutdown(SHUT_RD); the guest reads EOF and still writes RDACK.
        try:
            with connect(args.host, args.port) as stream:
                stream.settimeout(10.0)
                stream.sendall(b"\x07RDAT")
                ack = bytearray()
                while len(ack) < 5:
                    chunk = stream.recv(5 - len(ack))
                    if not chunk:
                        break
                    ack += chunk
                rows.append(f"shutrd ack={bytes(ack)!r}")
                stream.settimeout(3.0)
                rows.append(f"shutrd tail={read_eof(stream)!r}")
        except OSError as error:
            rows.append(f"shutrd error={error}")
        # Row 8: shutdown(SHUT_RDWR); the guest reads EOF and its write fails EPIPE.
        try:
            with connect(args.host, args.port) as stream:
                stream.settimeout(10.0)
                stream.sendall(b"\x08RDWR")
                rows.append(f"shutrdwr tail={read_eof(stream)!r}")
        except OSError as error:
            rows.append(f"shutrdwr error={error}")
        with open(args.result, "w", encoding="utf-8") as handle:
            handle.write("ok\n")
        if args.log:
            with open(args.log, "a", encoding="utf-8") as handle:
                handle.write("\n".join(rows) + "\n")
        for row in rows:
            log(row)
        return 0
    except Exception as error:  # noqa: BLE001 - diagnostic fixture
        with open(args.result, "w", encoding="utf-8") as handle:
            handle.write(f"fail {error}\n")
        if args.log:
            with open(args.log, "a", encoding="utf-8") as handle:
                handle.write(f"fail {error}\n")
        print(f"socket-conformance: fail {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
