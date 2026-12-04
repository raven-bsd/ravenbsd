#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""K432 full-stack SSH trace: turn the captured logs into one hop timeline.

The inputs are produced by ``tests/ssh/trace/trace.py``:

* the host client ``ssh -vvv`` log (packet send/receive types),
* the guest sshd DEBUG3 log (packet send/receive types),
* the serial log with the netd ``tx-debug`` writes and virtio-net lines,
* the QEMU virtio trace (queue notify/pop/fill/flush/notify), and
* the host strace read/write returns.

The confirmation is ``SSH2_MSG_CHANNEL_OPEN_CONFIRMATION`` (91).  The first hop
whose expected record is absent is the stopping hop; ``none`` means the client
received the confirmation.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

WINDOW_BEGIN = "K432-TRACE-BEGIN"
WINDOW_END = "K432-TRACE-END"
CONFIRM_TYPE = 91
CHANNEL_OPEN_TYPE = 90


def _load(path: str | None) -> str:
    return Path(path).read_text(encoding="utf-8", errors="replace") if path else ""


def _line_timestamp(line: str) -> float | None:
    match = re.match(r"^\s*(\d{9,}(?:\.\d+)?)\s", line)
    if not match:
        return None
    try:
        return float(match.group(1))
    except ValueError:
        return None


def _window(serial_text: str) -> tuple[list[str], float | None, float | None]:
    lines = serial_text.splitlines()
    begin = next((index for index, line in enumerate(lines) if WINDOW_BEGIN in line), None)
    if begin is None:
        return lines, None, None
    end = next((index for index in range(begin + 1, len(lines)) if WINDOW_END in lines[index]), None)
    if end is None:
        return lines, None, None
    begin_time = _line_timestamp(lines[begin])
    end_time = _line_timestamp(lines[end])
    return lines[begin + 1:end], begin_time, end_time


def _packet_events(text: str, direction: str) -> list[dict]:
    events = []
    for index, line in enumerate(text.splitlines()):
        match = re.search(rf"{direction} packet: type (\d+)", line)
        if match:
            events.append({"line": index, "type": int(match.group(1)), "text": line.strip()})
    return events


def _cipher(text: str) -> tuple[str, int]:
    match = re.search(r"kex: server->client cipher: (\S+) MAC: (\S+)", text)
    if not match:
        return "unknown", 0
    cipher, mac = match.group(1), match.group(2)
    # AEAD ciphers authenticate the record with a 16-byte tag.  The classic
    # ciphers append the negotiated MAC.  The four-byte packet length is part
    # of the plaintext record in both shapes.
    if "gcm" in cipher or "chacha20-poly1305" in cipher:
        return cipher, 16
    mac_len = {"hmac-sha2-256": 32, "hmac-sha2-512": 64, "hmac-sha1": 20,
               "umac-64": 8, "umac-128": 16}.get(mac, 0)
    return cipher, mac_len


def _strace_calls(text: str) -> list[dict]:
    calls = []
    pattern = re.compile(r"^\d+\s+(\d{9,}(?:\.\d+)?)\s+(read|write)\((\d+),.*=\s*(-?\d+)")
    for line in text.splitlines():
        match = pattern.match(line)
        if match:
            calls.append({"time": float(match.group(1)), "call": match.group(2),
                          "fd": int(match.group(3)), "return": int(match.group(4)),
                          "text": line.strip()})
    return calls


def _qemu_events(text: str) -> list[dict]:
    events = []
    pattern = re.compile(r"^\s*(?:(\d{9,}(?:\.\d+)?):\s+)?(\w+)\s*(.*)$")
    for line in text.splitlines():
        match = pattern.match(line)
        if not match:
            continue
        detail = match.group(3)
        queue = re.search(r"\bn\s+(\d+)\b", detail)
        vq = re.search(r"\bvq\s+(0x[0-9a-fA-F]+)", detail)
        events.append({"time": float(match.group(1)) if match.group(1) else None,
                       "event": match.group(2),
                       "queue": int(queue.group(1)) if queue else None,
                       "vq": vq.group(1) if vq else None,
                       "text": line.strip()})
    return events


def _in_window(value: float | None, begin: float | None, end: float | None) -> bool:
    if value is None or begin is None or end is None:
        return True
    return begin - 1.0 <= value <= end + 1.0


def build_timeline(*, client_log: str, server_log: str, serial_log: str,
                   qemu_trace: str = "", strace_log: str = "") -> dict:
    """Return the parsed hop timeline for one SSH command attempt."""
    window_lines, begin, end = _window(serial_log)
    cipher, overhead = _cipher(client_log)

    client_sends = _packet_events(client_log, "send")
    client_receives = _packet_events(client_log, "receive")
    server_sends = _packet_events(server_log, "send")
    server_receives = _packet_events(server_log, "receive")
    client_open = next((line for line in client_log.splitlines()
                        if "send packet: type 90" in line), None)
    client_confirm = next((line for line in client_receives
                           if line["type"] == CONFIRM_TYPE), None)
    server_open = next((line for line in server_receives
                        if line["type"] == CHANNEL_OPEN_TYPE), None)
    server_confirm = next((line for line in server_sends
                           if line["type"] == CONFIRM_TYPE), None)
    server_confirm_index = next((index for index, line in enumerate(server_sends)
                                 if line["type"] == CONFIRM_TYPE), None)
    open_confirm = next((line for line in client_log.splitlines()
                         if "open confirm rwindow" in line), None)

    netd_writes = []
    virtio_lines = []
    for line in window_lines:
        netd = re.search(r"netd: tx-debug send len=(\d+)", line)
        if netd:
            netd_writes.append({"len": int(netd.group(1)), "text": line.strip()})
        if "virtio-net:" in line:
            virtio_lines.append(line.strip())

    netd_confirm = None
    netd_index = None
    netd_candidates = [write for write in netd_writes if write["len"] - 66 == 44]
    frame_overhead = 66 if netd_candidates else overhead
    if netd_candidates:
        netd_confirm = netd_candidates[0]
        netd_index = netd_writes.index(netd_confirm)
    elif server_confirm_index is not None and server_confirm_index < len(netd_writes):
        netd_index = server_confirm_index
        netd_confirm = netd_writes[netd_index]
    if netd_confirm is None and overhead:
        for index, write in enumerate(netd_writes):
            if write["len"] - overhead == 44:
                netd_index = index
                netd_confirm = write
                break

    qemu = [event for event in _qemu_events(qemu_trace)
            if _in_window(event["time"], begin, end)]
    tx_vq = next((event["vq"] for event in qemu
                  if event["event"] == "virtio_queue_notify" and event["queue"] == 1), None)
    tx_events = []
    for event in qemu:
        if event["event"] not in ("virtio_queue_notify", "virtqueue_pop",
                                  "virtqueue_fill", "virtqueue_flush", "virtio_notify"):
            continue
        if event["queue"] == 1 or (tx_vq is not None and event["vq"] == tx_vq):
            tx_events.append(event)
        elif event["queue"] is None and event["vq"] is None:
            tx_events.append(event)
    pops = [event for event in tx_events if event["event"] == "virtqueue_pop"]
    virtio_confirm = []
    if pops:
        index = (server_confirm_index if server_confirm_index is not None
                 else (netd_index if netd_index is not None else 0))
        if index >= len(pops):
            index = len(pops) - 1
        start = tx_events.index(pops[index])
        virtio_confirm = [event for event in tx_events[start:start + 5]]
    if not virtio_confirm:
        virtio_confirm = tx_events[:5]

    calls = [call for call in _strace_calls(strace_log)
             if _in_window(call["time"], begin, end)]
    wire_len = netd_confirm["len"] if netd_confirm else None
    confirmation_read = next((call for call in calls
                              if call["call"] == "read" and call["return"] > 0
                              and (wire_len is None or call["return"] == wire_len)), None)
    if wire_len is None and confirmation_read:
        wire_len = confirmation_read["return"]
    plaintext = (wire_len - frame_overhead) if wire_len is not None else None

    hops = [
        {"hop": "client-send", "observed": client_open is not None,
         "evidence": client_open or "no client SSH_MSG_CHANNEL_OPEN send"},
        {"hop": "sshd-read", "observed": server_open is not None,
         "evidence": server_open["text"] if server_open else "no sshd receive type 90"},
        {"hop": "sshd-write", "observed": server_confirm is not None,
         "evidence": server_confirm["text"] if server_confirm else "no sshd send type 91"},
        {"hop": "netd-dispatch", "observed": netd_confirm is not None,
         "evidence": netd_confirm["text"] if netd_confirm else "no netd tx-debug send in window"},
        {"hop": "virtio-tx", "observed": bool(virtio_confirm or virtio_lines)
         if (qemu_trace or virtio_lines) else None,
         "evidence": (virtio_confirm[0]["text"] if virtio_confirm else
                      (virtio_lines[0] if virtio_lines else
                       ("no QEMU virtio event in window" if qemu_trace else
                        "QEMU trace not captured")))},
        {"hop": "client-read", "observed": client_confirm is not None,
         "evidence": client_confirm["text"] if client_confirm else "no client receive type 91"},
        {"hop": "client-channel", "observed": open_confirm is not None,
         "evidence": open_confirm or "no channel 0 open confirm"},
    ]

    if client_open is None:
        stopping = "client-send"
    elif server_open is None:
        stopping = "sshd-read"
    elif server_confirm is None:
        stopping = "sshd-write"
    elif netd_confirm is None:
        stopping = "netd-dispatch"
    elif client_confirm is None or open_confirm is None:
        if qemu_trace and not virtio_confirm:
            stopping = "virtio-tx"
        else:
            stopping = "client-read" if client_confirm is None else "client-channel"
    else:
        stopping = "none"

    return {
        "window": {"begin": begin, "end": end},
        "client": {"cipher": cipher, "auth_overhead": overhead,
                   "send_types": [item["type"] for item in client_sends],
                   "receive_types": [item["type"] for item in client_receives]},
        "server": {"send_types": [item["type"] for item in server_sends],
                   "receive_types": [item["type"] for item in server_receives]},
        "netd": {"writes": netd_writes, "confirmation": netd_confirm,
                 "candidates": netd_candidates},
        "virtio": {"events": tx_events, "confirmation": virtio_confirm,
                   "console": virtio_lines},
        "strace": {"calls": calls, "confirmation_read": confirmation_read},
        "confirmation": {"type": CONFIRM_TYPE, "wire_len": wire_len,
                         "auth_overhead": overhead,
                         "frame_overhead": frame_overhead,
                         "plaintext_len": plaintext},
        "hops": hops,
        "stopping_hop": stopping,
        "delivered": stopping == "none",
    }


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--client-log", required=True)
    parser.add_argument("--server-log", required=True)
    parser.add_argument("--serial-log", required=True)
    parser.add_argument("--qemu-trace", default="")
    parser.add_argument("--strace", default="")
    parser.add_argument("--out", required=True)
    args = parser.parse_args(argv)
    timeline = build_timeline(
        client_log=_load(args.client_log),
        server_log=_load(args.server_log),
        serial_log=_load(args.serial_log),
        qemu_trace=_load(args.qemu_trace),
        strace_log=_load(args.strace),
    )
    Path(args.out).write_text(json.dumps(timeline, indent=2) + "\n", encoding="utf-8")
    print(f"k432-timeline: stopping_hop={timeline['stopping_hop']} "
          f"delivered={timeline['delivered']} "
          f"confirmation={timeline['confirmation'].get('plaintext_len')} bytes")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
