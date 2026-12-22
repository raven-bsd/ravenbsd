#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
"""Pair RavenBSD and a diskless MPTCP-enabled Linux guest over two private links.

Run from the repo root: python3 tests/fixtures/pi4-radio/linux-peer.py VMLINUZ E1000.KO
Use a matching Linux kernel and module plus static busybox with udhcpd.
"""
import json
import os
import re
from pathlib import Path
import shutil
import socket
import subprocess
import sys

src = Path(__file__).resolve().parent
out = Path("build/fixtures/pi4-linux")
root = out / "peer"


def initfs(module):
    for directory in ("dev", "proc", "sys", "bin", "tmp"):
        (root / directory).mkdir(exist_ok=True, parents=True)
    shutil.copy(module, root / "e1000.ko")
    shutil.copy(shutil.which("busybox"), root / "bin/busybox")
    shutil.copy(src / "linux-init.sh", root / "init")
    (root / "init").chmod(0o755)
    subprocess.run(["cc", "-Wall", "-Werror", "-static", "-O2", src / "linux-echo.c",
                    "-o", root / "echo"], check=True)
    names = "\n".join(str(p.relative_to(root)) for p in sorted(root.rglob("*"))) + "\n"
    with (out / "peer.cpio").open("wb") as target:
        subprocess.run(["cpio", "--quiet", "-o", "-H", "newc"], input=names.encode(),
                       cwd=root, stdout=target, check=True)


def links():
    sockets = [socket.socket(socket.AF_INET, socket.SOCK_DGRAM) for _ in range(4)]
    for sock in sockets:
        sock.bind(("127.0.0.1", 0))
    ports = [s.getsockname()[1] for s in sockets]
    for sock in sockets:
        sock.close()
    linux, raven = [], []
    for i in [1, 0]:  # Reverse Raven PCI enumeration relative to pi4-radio.
        def net(a, b):
            return ["-netdev", f"socket,id=n{i},udp=127.0.0.1:{ports[a]},localaddr=127.0.0.1:{ports[b]}"]
        linux[0:0] = net(i, i + 2) + ["-device", f"e1000,netdev=n{i},mac=02:00:00:00:01:0{i+1}"]
        raven += net(i + 2, i) + [
            "-device", f"virtio-net-pci,id=path{i},netdev=n{i},mac=02:00:00:00:00:0{i+1},disable-legacy=on",
            "-object", f"filter-dump,id=trace{i},netdev=n{i},file={out}/path{i}.pcap"]
    return linux, raven


def run(kernel, module):
    initfs(module)
    subprocess.run(["sh", src / "build.sh", "linux"], check=True)
    linux, raven = links()
    qmp = "build/qtest/pi4-linux.qmp"
    args = ["-cpu", "max", "-nic", "none", "-qmp", f"unix:{qmp},server=on,wait=off", *raven]
    case = out / "pi4-linux.toml"
    case.write_text(f"""name = "pi4-linux"
arch = "x86_64"
profile = "base"
timeout_secs = 100
initfs = "{out}/initfs.img"
boot_cmdline = "console=ttyS0 test-exit=1"
qemu_extra = {json.dumps(args)}
expect_exit = "success"
[[step]]
wait = 'pi4-radio +Linux joined$'
send = '@qmp:{qmp}:set-link,path0,down'
delay_ms = 0
[[step]]
wait = 'pi4-radio +Linux backup echo$'
send = '@qmp:{qmp}:set-link,path0,up'
delay_ms = 0
[[step]]
wait = 'pi4-radio +Linux recovery echo$'
send = '@qmp:{qmp}:set-link,path1,down'
delay_ms = 0
[[step]]
wait = 'pi4-radio +Linux wired only$'
send = '@qmp:{qmp}:set-link,path1,up'
delay_ms = 0
[[expect]]
regex = 'pi4-radio +Linux TCP fallback passed$'
[[expect]]
regex = 'pi4-radio +Linux aggregation 4096 bytes$'
[[expect]]
regex = 'pi4-radio +ok$'
[[forbid]]
regex = 'panic|EXCEPTION|pi4-radio +failed'
""")
    cmd = ["timeout", "180", "qemu-system-x86_64", "-m", "384", "-display", "none",
           "-serial", "stdio", "-no-reboot", "-nodefaults", "-kernel", kernel,
           "-initrd", out / "peer.cpio", "-append", "console=ttyS0 panic=1 quiet", *linux]
    if os.access("/dev/kvm", os.R_OK | os.W_OK):
        cmd += ["-enable-kvm", "-cpu", "host"]
    with subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as peer:
        try:
            with (out / "linux.log").open("wb") as log:
                for line in peer.stdout:
                    log.write(line)
                    if b"linux-peer: ready" in line:
                        break
                else:
                    raise RuntimeError("Linux did not start, see linux.log")
                result = subprocess.run(["cargo", "xtask", "qtest", "--case", case, "--arch", "x86_64"])
                peer.terminate()
                log.write(peer.communicate(timeout=5)[0])
                result.check_returncode()
        finally:
            if peer.poll() is None:
                peer.kill()
    if b"linux-peer: extra=1 flags=2 echo backup" not in (out / "linux.log").read_bytes():
        raise RuntimeError("Linux did not confirm the second path")
    for i in [0,1]:
        # Inspect only the isolated guests' synthetic payload. Do not retain
        # the option decoder output (it includes the handshake keys).
        trace = subprocess.check_output(["tcpdump", "-nn", "-r", out / f"path{i}.pcap",
                                         f"src host 10.0.{i+2}.15 and dst port 443"])
        sizes = [int(n) for n in re.findall(rb"mptcp dss .*?length (\d+)", trace)]
        if sum(n for n in sizes if n > 16) < 1024:
            raise RuntimeError(f"Insufficient aggregation payload on path {i}: {sizes}")


if __name__ == "__main__":
    run(*sys.argv[1:])
