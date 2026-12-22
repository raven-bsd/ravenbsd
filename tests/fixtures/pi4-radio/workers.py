#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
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
log = out / "workers.log"
with socket.socket(socket.AF_UNIX) as server, log.open("wb") as stream:
    server.bind(str(sock))
    server.listen(1)
    server.settimeout(4)
    with subprocess.Popen(args, stdout=stream, stderr=subprocess.STDOUT) as guest:
        try:
            serial, _ = server.accept()
            with serial, serial.makefile("rb") as commands:
                serial.settimeout(7)
                for opcode, extra in [(b"\x03\x0c", b""), (b"\x01\x10", bytes.fromhex("09 3412 09 0f00 7856"))]:
                    cmd = commands.read(4)
                    assert cmd == b"\x01" + opcode + b"\x00", cmd
                    serial.sendall(bytes([4, 14, 4 + len(extra), 1]) + opcode + b"\0" + extra)
                try:
                    guest.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    pass
        finally:
            guest.terminate()
            sock.unlink(missing_ok=True)
text = re.sub(r"\x1b\[[0-9;]*m", "", log.read_text(errors="replace"))
text = " ".join(text.split())
for marker in ["source=rng200", "live DTB shared SDIO=true mini-UART BT=true", "SDIO identification:",
               "BT manufacturer=0xf HCI=0x1234 LMP=0x5678", "sdio-probe exit=1",
               "aux-probe exit=0", "disk survived radio exit", "emmc2 exit=0", "init exited (0)"]:
    assert marker in text, (marker, text[-1800:])
assert not re.search("panic|EXCEPTION", text)
print("BCM2711: SDIO absent, AUX H4 identity, optional exits and disk IRQ passed")
