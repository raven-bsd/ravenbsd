#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Pair RavenBSD and a diskless MPTCP-enabled Linux guest over two private links.

Run from the repo root: python3 tests/fixtures/pi4-radio/linux-peer.py VMLINUZ E1000.KO [--passive]
Use a matching Linux kernel and module plus static busybox with udhcpd.
--passive uses Linux's userspace MPTCP path manager (tested on 5.19).
The private PCAPs include handshake material. Do not publish them.
"""
import argparse
import json
import os
import re
from pathlib import Path
import shutil
import socket
import subprocess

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


def passive_steps(qmp):
    steps = []
    for cycle in range(3):
        for stage, device, state in [("joined", 0, "down"), ("backup", 0, "up"),
                                     ("restored", 1, "down"), ("wired", 1, "up")]:
            steps.append(f"""[[step]]
wait = 'pi4-radio +passive {cycle} {stage}$'
send = '@qmp:{qmp}:set-link,path{device},{state}'
delay_ms = 0
""")
    return "".join(steps) + """[[expect]]
regex = 'pi4-radio +passive accepted once$'
[[expect]]
regex = 'pi4-radio +passive Linux MP_JOIN confirmed$'
[[expect]]
regex = 'pi4-radio +passive 3 cycles 196608 bytes verified$'
[[expect]]
regex = 'pi4-radio +ok$'
[[expect]]
regex = '^init exited \\(0\\)$'
[[forbid]]
regex = 'panic|EXCEPTION|pi4-radio +failed'
"""


def verify_progress(serial):
    """Include QMP, carrier detection and the full 16 KiB round trip in each budget."""
    log = serial.read_text(errors="replace")
    marks = [float(t) for t in re.findall(
        r"^(\d+\.\d+) +pi4-radio +passive (?:[0-2] (?:joined|backup|restored|wired)|3 cycles)", log, re.M)]
    if len(marks) != 13:
        raise RuntimeError("Incomplete carrier transition timing")
    times = [round(b - a, 2) for a, b in zip(marks, marks[1:])]
    warnings = re.findall(r"netd +TX (?:buffers exhausted|ring full|ring layout rejected)", log)
    print(f"passive: TX queue warnings={len(warnings)}, 16 KiB stage seconds={times}")
    ready = [float(t) for t in re.findall(r"^(\d+\.\d+) +pi4-radio +carrier ", log, re.M)]
    if ready:
        if len(ready) != 12 or not all(a <= r <= b for a, r, b in zip(marks, ready, marks[1:])):
            raise RuntimeError("Missing or misplaced carrier confirmation")
        print("passive: QMP through active path seconds=", [round(r-a, 2) for a, r in zip(marks, ready)])
        print("passive: exchange through next marker seconds=", [round(b-r, 2) for r, b in zip(ready, marks[1:])])
    # One second for polled carrier changes, two for traffic and recovery.
    if warnings or max(times) > 3 or min(times) < 0:
        raise RuntimeError(f"TX warnings={len(warnings)}, slowest stage={max(times):.2f}s (limit 3s)")


def verify_passive(directory):
    # Keep decoded MPTCP options private; only report direction and byte counts.
    base = None
    stage_size = 16384
    total = 12 * stage_size
    for i, option in enumerate(["capable", "join"]):
        peer, server = f"10.0.{2+i}.2", f"10.0.{2+i}.15"
        trace = subprocess.check_output(["tcpdump", "-nn", "-r", directory / f"path{i}.pcap",
                                         f"host {peer} and host {server} and port 8443"]).decode()
        incoming = [line for line in trace.splitlines() if f"> {server}.8443:" in line]
        outgoing = [line for line in trace.splitlines() if f"IP {server}.8443 >" in line]
        handshake = f"mptcp {option}"
        if not (any("Flags [S" in row and handshake in row for row in incoming)
                and any("Flags [S." in row and handshake in row for row in outgoing)
                and any("Flags [.]" in row and handshake in row for row in incoming)):
            raise RuntimeError(f"path{i}: missing Linux-initiated MP_{option.upper()} handshake")
        # Count unique DSNs, not retransmissions. The primary's one-byte
        # invitation precedes three rounds of WLAN, wired, wired, wired.
        covered = bytearray(total + 1)
        for row in outgoing:
            length = re.search(r"length (\d+)$", row)
            if not length or not (size := int(length[1])):
                continue
            mapping = re.search(r"mptcp dss .*?seq (\d+) subseq \d+ len (\d+)", row)
            if not mapping or int(mapping[2]) != size:
                raise RuntimeError(f"path{i}: missing or inconsistent RavenBSD DSS mapping")
            seq = int(mapping[1])
            if base is None:
                if i or size != 1:
                    raise RuntimeError("Missing MP_JOIN invitation")
                base = seq
            start = (seq - base) % (1 << 64)
            if start + size > len(covered):
                raise RuntimeError(f"path{i}: DSS range outside the accepted stream")
            covered[start:start + size] = b"\1" * size
        expected = bytes([1 - i]) + b"".join(
            bytes([int((stage % 4 == 0) == bool(i))]) * stage_size for stage in range(12))
        if covered != expected:
            raise RuntimeError(f"path{i}: DSS ranges do not match the twelve carrier transitions")
        print(f"path{i}: Linux MP_{option.upper()}, {sum(covered[1:])} unique RavenBSD payload bytes")
    log = (directory / "linux.log").read_bytes()
    stages = re.findall(rb"linux-peer: paths=2 verified stage (\d+)", log)
    if (list(map(int, stages)) != list(range(12))
            or b"linux-peer: passive 3 cycles 196608 bytes verified" not in log
            or b"linux-peer: error" in log):
        raise RuntimeError("Linux did not verify the entire accepted stream")


def run(kernel, module, passive=False):
    initfs(module)
    subprocess.run(["sh", src / "build.sh", "passive" if passive else "linux"], check=True)
    linux, raven = links()
    qmp = f"build/qtest/{out.name}.qmp"
    args = ["-cpu", "max", "-nic", "none", "-qmp", f"unix:{qmp},server=on,wait=off", *raven]
    case = out / f"{out.name}.toml"
    header = f"""name = "{out.name}"
arch = "x86_64"
profile = "base"
timeout_secs = 100
initfs = "{out}/initfs.img"
boot_cmdline = "console=ttyS0 test-exit=1"
qemu_extra = {json.dumps(args)}
expect_exit = "success"
"""
    case.write_text(header + (passive_steps(qmp) if passive else f"""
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
"""))
    cmd = ["timeout", "180", "qemu-system-x86_64", "-m", "384", "-display", "none",
           "-serial", "stdio", "-no-reboot", "-nodefaults", "-kernel", kernel,
           "-initrd", out / "peer.cpio", "-append", "console=ttyS0 panic=1 quiet" +
           (" -- passive" if passive else ""), *linux]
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
    if passive:
        verify_progress(Path("build/qtest") / f"{out.name}.log")
        return verify_passive(out)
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
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kernel")
    parser.add_argument("module")
    parser.add_argument("--passive", action="store_true")
    args = parser.parse_args()
    if args.passive:
        out = Path("build/fixtures/pi4-passive")
        root = out / "peer"
    run(args.kernel, args.module, args.passive)
