#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Probe workers on diskless BCM2711 with a scripted AUX HCI peer."""
import os
from pathlib import Path
import re
import socket
import subprocess
import sys

out = Path(sys.argv[1])
sock = out / "aux.sock"
sock.unlink(missing_ok=True)
args = [
    os.environ["QEMU_PI4"], "-M", "raspi4b", "-smp", "4", "-display", "none",
    "-monitor", "none", "-serial", "stdio", "-serial", f"unix:{sock}",
    "-no-reboot", "-kernel", str(out / "kernel8.img"), "-dtb", os.environ["PI4_APPLIED_DTB"],
    "-append", "console=ttyAMA0 loglevel=info",
]

def run(tag, version, name, markers):
    log = out / f"{tag}.log"
    with socket.socket(socket.AF_UNIX) as server, log.open("wb") as stream:
        server.bind(str(sock))
        server.listen(1)
        server.settimeout(4)
        with subprocess.Popen(args, stdout=stream, stderr=subprocess.STDOUT) as guest:
            try:
                serial, _ = server.accept()
                with serial, serial.makefile("rb") as commands:
                    serial.settimeout(7)
                    for opcode, extra in [(b"\x03\x0c", b""), (b"\x01\x10", version),
                                          (b"\x14\x0c", name)]:
                        cmd = commands.read(4)
                        assert cmd == b"\x01" + opcode + b"\x00", cmd
                        serial.sendall(bytes([4, 14, 4 + len(extra), 1]) + opcode + b"\0" + extra)
                    try:
                        guest.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        guest.terminate()
                        guest.wait(timeout=3)
                    assert not commands.read(1), "identification sent an additional command"
            finally:
                guest.terminate()
                sock.unlink(missing_ok=True)
    text = re.sub(r"\x1b\[[0-9;]*m", "", log.read_text(errors="replace"))
    text = " ".join(text.split())
    for marker in ["source=rng200", "live DTB shared SDIO=true mini-UART BT=true",
                   "SDIO identification:", "sdio-probe exit=1", "disk survived radio exit",
                   "emmc2 exit=0", "init exited (0)", *markers]:
        assert marker in text, (marker, text[-1800:])
    assert not re.search("panic|EXCEPTION", text)
    print(f"BCM2711: {tag} AUX identity, SDIO absent, optional exits and disk IRQ passed")


local = b"BCM4345C0"
rom = bytes.fromhex("09 0000 09 0f00 1961")
run("workers", bytes.fromhex("09 3412 09 0f00 7856"), local.ljust(248, b"\0"),
    ["BT manufacturer=0xf HCI=0x1234 LMP=0x5678", "no patch matches", "aux-probe exit=0"])
run("workers-match", rom, local.ljust(248, b"\0"),
    ["BT Local Name verified: BCM4345C0.hcd", "aux-probe exit=0"])
run("workers-short", rom, local, ["HCI=0x0c14 Completion", "aux-probe exit=1"])
