#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""AArch64 virt SSH transfer and last-session tests. Requires paramiko and pexpect.

Build a clean 0.1.0-ufs image with --output build/qtest/idle-ssh/esp.img,
then run python3 tests/ssh/idle-output.py. All keys and disk writes are local
to a disposable guest. Only the guest console observes session collection.
"""
import argparse
import base64
from contextlib import contextmanager
import hashlib
import os
from pathlib import Path
import re
import select
import shutil
import socket
import subprocess as sp
import sys
import tempfile
import threading
import time

import paramiko
import pexpect
from pexpect.popen_spawn import PopenSpawn

ROOT = Path(__file__).resolve().parents[2]
sys.dont_write_bytecode = True
sys.path.insert(0, str(ROOT / "tests/soak"))
import run as soak  # noqa: E402


def check(ok, message):
    if not ok:
        raise AssertionError(message)


def note(message):
    print(f"{time.monotonic():.3f} {message}", flush=True)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def stage(work, args):
    """Prepare a fresh UFS disk with pinned server and client identities."""
    root = work / "root.img"
    for path in (args.image, args.root):
        note(f"input {path} sha256={digest(path.read_bytes())}")
    shutil.copyfile(args.root, root)
    sp.run(["cargo", "build", "-q", "-p", "ufs-inject", "-p", "raven-dtrace"], check=True)
    inject = ["target/debug/ufs-inject", "--offset", "17408", "--size", "268435456", root]

    def put(src, dest, mode="0600"):
        sp.run([*inject, "put", src, dest, "--mode", mode, "--parents"], check=True)

    for key in ("host", "client"):
        sp.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", work / key], check=True)
    put(work / "host", "/etc/ssh/ssh_host_ed25519_key")
    put(work / "host.pub", "/etc/ssh/ssh_host_ed25519_key.pub", "0644")
    put(work / "client.pub", "/root/.ssh/authorized_keys")
    config = (ROOT / "profiles/0.1.0-ufs.d/sshd_config").read_text()
    (work / "config").write_text(config.replace("PasswordAuthentication yes", "PasswordAuthentication no"))
    put(work / "config", "/etc/ssh/sshd_config", "0644")
    if args.listener:
        note(f"test listener sha256={digest(args.listener.read_bytes())}")
        put(args.listener, "/sbin/sshd", "0755")
    if args.boot:
        put(args.boot, "/sbin/dmesg", "0755")
    sysroot = ROOT / "build/aarch64/sysroot"
    lib = sysroot / "usr/lib"
    with (work / "raven_host_numbers.h").open("w") as header:
        sp.run(["python3", "addons/drivers/rump/gen-numbers.py", "crates/raven-abi/src/syscall.rs"],
               stdout=header, check=True)
    sp.run(["clang", "--target=aarch64-unknown-ravenbsd", f"--sysroot={sysroot}", "-O2",
            "-Wall", "-Wextra", "-Werror", "-ffreestanding", "-fno-stack-protector",
            "-fno-pie", "-ffunction-sections", "-fdata-sections", "-Iaddons/drivers/rump/include",
            f"-I{work}", "-c", "tests/ssh/idle-output.c", "-o", work / "probe.o"], check=True)
    toolchain = Path(sp.check_output(["rustc", "--print", "sysroot"], text=True).strip())
    host = re.search(r"host: (\S+)", sp.check_output(["rustc", "-vV"], text=True))[1]
    sp.run([toolchain / f"lib/rustlib/{host}/bin/gcc-ld/ld.lld", "-static", "-Txtask/brush-aarch64.ld",
            "-z", "max-page-size=4096", "--gc-sections", lib / "crt1.o", lib / "crti.o",
            work / "probe.o", lib / "libc.a", lib / "crtn.o", "-o", work / "probe"], check=True)
    put(work / "probe", "/bin/ssh-io", "0755")
    put(ROOT / "tests/ssh/idle-output.sh", "/bin/io", "0644")


@contextmanager
def qemu(cmd):
    # Like qtest, continuously drain serial output, including while SSH
    # is active. A full host terminal can block QEMU during Brush redraws.
    vm = PopenSpawn(cmd, encoding="utf-8", codec_errors="replace", timeout=90)
    try:
        yield vm
        check(vm.proc.wait(timeout=5) == 0, "QEMU failed")
    finally:
        if vm.proc.poll() is None:
            vm.proc.kill()
            vm.proc.wait()


def console(vm, request, timeout=30):
    vm.sendline(request)
    vm.expect(r"(?m)^io-ready\r*\n", timeout=timeout)
    text = vm.before.replace("\r", "")
    return text


def processes(vm):
    text = console(vm, "ps")
    rows = re.findall(r"(?m)^(\d+) (\d+) [RSIZ] \S+ \d+ (.+)$", text)
    check(rows, f"no process table: {text[-400:]}")
    return {int(pid): (int(parent), command) for pid, parent, command in rows}


def connect(port, work):
    client = paramiko.SSHClient()
    public = (work / "host.pub").read_text().split()
    key = paramiko.Ed25519Key(data=base64.b64decode(public[1]))
    client.get_host_keys().add(f"[127.0.0.1]:{port}", public[0], key)
    client.set_missing_host_key_policy(paramiko.RejectPolicy())
    note(f"connect 127.0.0.1:{port} pinned host={digest(key.asbytes())}")
    client.connect("127.0.0.1", port=port, username="root", allow_agent=False, look_for_keys=False,
                   pkey=paramiko.Ed25519Key.from_private_key_file(str(work / "client")),
                   timeout=15, banner_timeout=30, auth_timeout=30)
    note("authenticated with public key")
    return client


def run(transport, command, pause=False):
    """Use one channel per command; a small receive window forces backpressure."""
    note(f"exec {command}")
    streams = [bytearray(), bytearray()]
    with transport.open_session(window_size=65536, timeout=30) as channel:
        channel.settimeout(30)
        # Paramiko waits on a separate event for the exec reply. Socket
        # timeouts alone do not bound a server that never acknowledges it.
        watchdog = threading.Timer(45, transport.close)
        watchdog.start()
        try:
            channel.exec_command(command)
        finally:
            watchdog.cancel()
        channel.shutdown_write()
        deadline = time.monotonic() + 90
        while True:
            for index, (ready, receive) in enumerate(((channel.recv_ready, channel.recv),
                                                      (channel.recv_stderr_ready, channel.recv_stderr))):
                if ready():
                    streams[index].extend(receive(16384))
                    note(f"channel={channel.get_id()} stdout={len(streams[0])} stderr={len(streams[1])}")
            if pause and len(streams[0]) >= 32768:
                note("pause reader")
                time.sleep(1)
                note("resume reader")
                pause = False
            if not channel.recv_ready() and not channel.recv_stderr_ready():
                if channel.eof_received and channel.exit_status_ready():
                    break
                check(not channel.closed, "channel closed without EOF/status")
                if channel.eof_received:
                    # The channel stays readable after EOF until status arrives.
                    time.sleep(0.01)
                else:
                    select.select([channel], [], [], 0.1)
            if time.monotonic() > deadline:
                raise TimeoutError(f"stalled stdout={len(streams[0])} stderr={len(streams[1])}")
        status = channel.recv_exit_status()
    note(f"EOF status={status} bytes={list(map(len, streams))} sha256={list(map(digest, streams))}")
    check(status == 0, f"status={status} stderr={streams[1][-400:]!r}")
    check(not pause, "stream ended before pause")
    return tuple(map(bytes, streams))


def verify(data, expected):
    check(len(data) == len(expected), f"length {len(data)} != {len(expected)}")
    check(digest(data) == digest(expected), "digest mismatch")


def test_same_session_output_progress(transport):
    block = bytes(range(256)) * 17
    expected = [b"".join(block[i:i + size] for i in range(64)) for size in (4096, 1024)]
    for pause in (False, True):
        data = run(transport, "/bin/ssh-io", pause=pause)
        for actual, wanted in zip(data, expected):
            verify(actual, wanted)
    try:
        verify(data[0][:-1], expected[0])
    except AssertionError as error:
        note(f"truncation rejected after status 0: {error}")
    else:
        raise AssertionError("truncation passed")
    check(run(transport, "echo same-transport") == (b"same-transport\n", b""), "follow-up failed")


def trace_control(transport, vm, pid, out):
    command = f"/bin/dtrace capture --pid {pid} --seconds 2"
    for where in ("local", "stream"):
        if where == "local":
            result = console(vm, f"trace {pid}")
            check("stored:0" in result.splitlines(), result[-250:])
            # Read the stored control over the guest console, independent
            # of the transport being tested.
            raw = console(vm, "fetch")
            data, err = raw.encode(), b""
        else:
            data, err = run(transport, command)
        log = out / (where + ".dtr")
        log.write_bytes(data)
        check(not err and data and data.splitlines()[-1].startswith(b"DTR1 END "),
              f"missing footer or stderr: {err!r}")
        check(re.match(rb"DTR1 BEGIN \d+ pid %d " % pid, data.lstrip()), "wrong trace target")
        report = sp.run(["target/debug/raven-dtrace", "report", log], capture_output=True)
        (out / (where + ".report")).write_bytes(report.stdout + report.stderr)
        note(f"{where} report: {report.stdout[:300]!r}")
        report.check_returncode()


def last_session_reaped_without_next_accept(vm, client, listener, port, work):
    rows = processes(vm)
    monitor, = [pid for pid, row in rows.items() if row == (listener, "/usr/libexec/sshd-session")]
    session, = [pid for pid, row in rows.items() if row == (monitor, "/usr/libexec/sshd-session")]
    note(f"listener={listener} monitor={monitor} session={session}")
    vm.sendline(f"arm {listener} {monitor} {session}")
    vm.expect(f"observer: armed {listener} ", timeout=15)
    begin = time.monotonic()
    client.close()
    vm.expect(r"(?m)^observed:(\d+)", timeout=10)
    text = vm.before.replace("\r", "")
    note(f"observer after close ({time.monotonic()-begin:.3f}s): {text.strip()}")
    check(vm.match[1] == "0", "session not collected")
    elapsed, gap = map(int, re.search(r"observer: elapsed-us (\d+) (\d+)", text).groups())
    check(gap < 250000 and elapsed <= 1000000 + gap, "collection exceeded interval and sample gap")
    vm.expect(r"(?m)^io-ready\r*\n", timeout=10)
    check(processes(vm).get(listener) == (1, "/sbin/sshd"), "listener disappeared")
    with connect(port, work) as again:
        check(run(again.get_transport(), "echo reconnected") == (b"reconnected\n", b""), "reconnect failed")


def interactive_monitor(transport, vm, listener):
    """Measure an actual rtop PTY, using only the guest console for observation."""
    with transport.open_session(timeout=30) as channel:
        channel.settimeout(20)
        channel.get_pty(term="xterm-256color", width=120, height=40)
        channel.exec_command("exec /bin/rtop")
        # Wait for the synchronized end of the initial full-screen draw.
        end = b"\x1b[?2026l"
        data = bytearray()
        while end not in data:
            block = channel.recv(16384)
            check(block and len(data) < 262144, f"no initial frame: {data[-200:]!r}")
            data.extend(block)
        # crossterm's event source installs its SIGWINCH self-pipe on the first event::poll()
        # after drawing. Wait for one refresh frame before signalling.
        while data.count(end) < 2:
            block = channel.recv(16384)
            check(block and len(data) < 262144, f"no refresh frame: {data[-200:]!r}")
            data.extend(block)
        rows = processes(vm)
        monitor, = [p for p, row in rows.items() if row == (listener, "/usr/libexec/sshd-session")]
        session, = [p for p, row in rows.items() if row == (monitor, "/usr/libexec/sshd-session")]
        targets = {"ssh": session}
        for name in ("ptyd", "netd", "rtop"):
            targets[name], = [p for p, (_, cmd) in rows.items() if Path(cmd).name == name]
        note(f"interactive PIDs {targets}")
        # A terminal resize delivers SIGWINCH to rtop. Drain buffered frames, deliver the
        # signal, and require a redraw. A blocking kernel socket behind a nonblocking libc
        # descriptor used to wedge rtop in the signal self-pipe drain.
        while channel.recv_ready():
            data.extend(channel.recv(16384))
        run(transport, f"kill -s WINCH {targets['rtop']}")
        redrawn = bytearray()
        deadline = time.monotonic() + 5
        while end not in redrawn:
            check(time.monotonic() < deadline,
                  f"no redraw after SIGWINCH: {bytes(redrawn[-200:])!r}")
            if channel.recv_ready():
                block = channel.recv(16384)
                check(block and len(redrawn) < 1048576, "rtop failed after SIGWINCH")
                redrawn.extend(block)
            else:
                time.sleep(0.01)
        data.extend(redrawn)
        note(f"sigwinch redraw ok bytes={len(redrawn)}")
        servers = {name: next(p for p, (_, cmd) in rows.items() if Path(cmd).name == name)
                   for name in ("procfsd", "vfsd", "fsd-ufs", "init")}
        report = console(vm, "sample " + " ".join(map(str, servers.values())))
        note(f"servers {servers}\n{report.strip()}")
        check("sampled:0" in report.splitlines(), "incomplete server sample")
        window = int(re.search(r"interval-us (\d+)", report)[1]) / 1e6
        server_counts = dict(re.findall(r"switches (\d+) (\d+)", report))
        server_rates = {n: int(server_counts[str(p)]) / window for n, p in servers.items()}
        report = console(vm, "sample " + " ".join(map(str, targets.values())))
        note(report.strip())
        check("sampled:0" in report.splitlines(), "incomplete process sample")
        seconds = int(re.search(r"interval-us (\d+)", report)[1]) / 1e6
        switches = dict(re.findall(r"switches (\d+) (\d+)", report))
        rates = {name: round(int(switches[str(pid)]) / seconds, 2) for name, pid in targets.items()}
        note(f"voluntary switches/s: {rates}")
        while data.count(end) < 3 or channel.recv_ready():
            block = channel.recv(16384)
            check(block and len(data) < 1048576, "missing dashboard updates")
            data.extend(block)
        # Select one server and record while the normal workload continues.
        channel.sendall(b"/procfsd\rt\r")
        trace = bytearray()
        while b"SYSCALL" not in trace or b"?2026l" not in trace[trace.find(b"SYSCALL"):]:
            block = channel.recv(16384)
            check(block and len(trace) < 1048576, f"capture did not finish: {trace[-500:]!r}")
            trace.extend(block)
        text = re.sub(rb"\x1b\[[0-9;?]*[a-zA-Z]", b"", trace)
        note(f"capture: {text[-500:]!r}")
        # Native tracing separates IPC events from ordinary syscall pairs.
        # A fresh procfs scan must fetch both identity and usage data.
        target = f"target={servers['procfsd']}events=".encode()
        check(target in text and b"observe" in text and b"proc_pid_info" in text,
              "missing procfsd sampling syscalls during capture")
        channel.sendall(b"q")
        while True:
            block = channel.recv(16384)
            if not block:
                break
            data.extend(block)
            check(len(data) < 1048576, "rtop failed to quit")
        check(channel.recv_exit_status() == 0, "rtop exit")
        note(f"frames={data.count(end)} bytes={len(data)}")
        check(data.count(end) >= 3, "missing dashboard updates")
        # A dashboard redraw needs a few PTY transfers and a procfs scan.
        # The old 1 ms rescan alone cost >250 switches/s in each server.
        check(max(rates.values()) < 100, "excessive terminal polling")
        check(server_rates["procfsd"] < 35 and server_rates["vfsd"] < 85,
              f"excessive dashboard IPC: {server_rates}")


def guest(args, work):
    stage(work, args)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    firmware = work / "vars.fd"
    shutil.copyfile(os.environ.get("RAVEN_AAVMF_VARS", soak.DEFAULT_AAVMF_VARS), firmware)
    cmd = soak.qemu_argv("aarch64", ("tcg", 1, "tcg1"), args.image, firmware)
    cmd += ["-snapshot", "-global", "virtio-mmio.force-legacy=false", "-device", "virtio-rng-device",
            "-netdev", f"user,id=n0,hostfwd=tcp:127.0.0.1:{port}-:22",
            "-device", "virtio-net-pci,netdev=n0,disable-legacy=on",
            "-drive", f"if=none,id=ufs,format=raw,file={work}/root.img",
            "-device", "virtio-blk-pci,drive=ufs,disable-legacy=on"]
    with (args.out / "serial.log").open("w") as log, qemu(cmd) as vm:
        vm.logfile_read = log
        vm.expect(r"RavenBSD kernel 0\.1 \(aarch64\) ([a-f0-9]+) ")
        note(f"guest revision={vm.match[1]}")
        vm.expect("login:")
        if args.boot:
            # Leave the console alone across the old five-second session
            # deadline. Measure guest log timestamps, independent of host TCG speed.
            time.sleep(20)
        vm.sendline("root")
        vm.expect("Password:")
        start = time.monotonic()
        vm.sendline("raven")
        vm.expect("raven# ")
        note(f"password to prompt (host seconds): {time.monotonic() - start:.3f}")
        try:
            log_text = console(vm, "sh /bin/io", 100)
            check("Server listening on" in log_text, log_text[-300:])
            rows = processes(vm)
            listener, = [p for p, (_, name) in rows.items() if name == "/sbin/sshd"]
            if args.boot:
                listing = console(vm, "ps")
                init = re.search(r"(?m)^1 0 \S+ \S+ (\d+) /init$", listing)
                check(init, "missing PID 1 thread count")
                note(f"resident init threads={init[1]}")
            with connect(port, work) as client:
                if args.boot:
                    boot = console(vm, "boot")
                    marks = {}
                    for service in ("getty", "netd", "sshd"):
                        match = re.search(rf"(?m)^(\d+\.\d+) svcd: {service} up", boot)
                        check(match, f"missing {service} milestone")
                        marks[service] = float(match[1])
                    note(f"boot seconds {marks}")
                    check(0 < marks["netd"] - marks["getty"] < 4, "unattended boot stalled")
                elif args.rtop:
                    watchdog = threading.Timer(90, client.close)
                    watchdog.start()
                    try:
                        interactive_monitor(client.get_transport(), vm, listener)
                    finally:
                        watchdog.cancel()
                elif not args.reap_only:
                    test_same_session_output_progress(client.get_transport())
                    trace_control(client.get_transport(), vm, listener, args.out)
                if not args.rtop and not args.boot:
                    last_session_reaped_without_next_accept(vm, client, listener, port, work)
        except Exception:
            for cmd in ("ps", "net", "log"):
                try:
                    print(console(vm, cmd, 10)[-1600:])
                except (pexpect.TIMEOUT, pexpect.EOF):
                    break
            raise
        vm.sendline("off")
        vm.expect(pexpect.EOF, timeout=20)
    note("PASS")


if __name__ == "__main__":
    os.chdir(ROOT)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", type=Path, default=Path("build/qtest/idle-ssh/esp.img"))
    parser.add_argument("--root", type=Path, default=Path("build/aarch64/0.1.0-ufs-root.img"))
    parser.add_argument("--out", type=Path, default=Path("build/qtest/idle-ssh"))
    parser.add_argument("--listener", type=Path, help="override listener in the private guest only")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--reap-only", action="store_true")
    mode.add_argument("--rtop", action="store_true", help="measure rtop over an interactive SSH PTY")
    mode.add_argument("--boot", type=Path, metavar="DMESG", help="time unattended boot using a guest dmesg binary")
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.out) as folder:
        guest(args, Path(folder))
