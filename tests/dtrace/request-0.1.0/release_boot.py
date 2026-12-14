# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Paired installed-image activation; no rebuild between Off and Armed legs."""
import json
import os
from pathlib import Path
import re
import select
import shutil
import struct
import subprocess
import sys
import time
import uuid

from acceptance import ROOT, command, decode, events, require, sha, check_early_boot, check_login_budget

sys.path.insert(0, str(ROOT / "tests/boot/0.1.0-ufs-gate"))
import gate


def esp_offset(path):
    with path.open("rb") as stream:
        stream.seek(512)
        header = stream.read(512)
        require(header[:8] == b"EFI PART", "missing GPT")
        table, count, size = struct.unpack_from("<QII", header, 72)
        require(0 < count <= 128 and size == 128, "unexpected GPT table")
        stream.seek(table * 512)
        for _ in range(count):
            entry = stream.read(size)
            if entry[:16] == uuid.UUID("c12a7328-f81f-11d2-ba4b-00a0c93ec93b").bytes_le:
                return struct.unpack_from("<Q", entry, 32)[0] * 512
    raise ValueError("no ESP partition")


def boot_config(original, token):
    require("dtrace=" not in original, "input image already carries a tracing token")
    replacement = r'cmdline = "\1' + (" " + token if token else "") + '"'
    changed, count = re.subn(r'^cmdline = "([^"]*)"$', replacement, original, flags=re.MULTILINE)
    require(count == 1, "need exactly one installed cmdline")
    return changed


def check_report(code, text):
    # §6 permits exit 3 for explicitly lossy capture/report; §9 requires
    # correlated live evidence, not an impossible loss-free high-volume service
    # trace at the fixed four-lines/100ms budget. Never accept transport damage
    # or silently turn the reported loss into a clean capture.
    summaries = re.findall(
        r"^capture=[1-9][0-9]* health=(clean|lossy) cut_ns=[0-9]+ "
        r"full=([0-9]+) unsupported=([0-9]+) copy=([0-9]+) "
        r"coverage=([0-9]+) discard=([0-9]+)$", text, re.MULTILINE,
    )
    require(len(summaries) == 1, "incomplete or missing boot export")
    require(re.findall(r"^transcript_missing=.*$", text, re.MULTILINE) ==
            ["transcript_missing=Some(0) malformed=0 clipped=0"],
            "damaged boot export transport")
    health, *counts = summaries[0]
    loss = sum(map(int, counts))
    require((code, health, loss == 0) in ((0, "clean", True), (3, "lossy", False)),
            "boot report status/loss contradiction")
    return {"health": health, "report_exit": code,
            **dict(zip(("full", "unsupported", "copy", "coverage", "discard"), map(int, counts)))}


class Serial(gate.Serial):
    def __init__(self, process):
        super().__init__(process, 80)
        self.started = time.monotonic()
        self.seen = {}

    def _drain(self):
        ready, _, _ = select.select([self.process.stdout], [], [], 0.01)
        if not ready:
            return
        data = os.read(self.process.stdout.fileno(), 4096)
        if not data:
            return
        self.raw.extend(data)
        self.text = gate.strip_ansi(bytes(self.raw))
        now = time.monotonic()
        for name, pattern in [("loader", r"loader: RavenBSD loader"),
                              ("kernel", r"RavenBSD kernel 0\.1"),
                              ("login", r"(?m)login: ?$")]:
            if name not in self.seen and re.search(pattern, self.text):
                self.seen[name] = now

    def since(self, start, pattern, timeout, prompt=False, raw_text=False):
        # A command is not ready for more input merely because it printed a marker:
        # the foreground process must retire and brush must redraw its empty prompt.
        end = time.monotonic() + timeout
        regex = re.compile(pattern, re.MULTILINE)
        while time.monotonic() < end:
            self._drain()
            data = bytes(self.raw[start:])
            fresh = data.decode("utf-8", "replace") if raw_text else gate.strip_ansi(data)
            matched = regex.search(fresh)
            if matched and (not prompt or re.search(r"(?m)^raven# ?$", fresh[matched.end():])):
                return fresh
            require(self.process.poll() is None, "release VM exited before command result")
        raise ValueError("release command timeout: " + pattern)

    def issue(self, line, pattern):
        start = len(self.raw)
        self.send(line)
        return self.since(start, pattern, 5, prompt=True)

    def export(self, start, timeout):
        # A serial read may end anywhere in the footer, including its CRC.
        # Readiness is framing only; events() and the shipped decoder still
        # validate the complete footer, checksum and loss accounting.
        # Terminal rendering maps a bare CR to LF; framing must instead see
        # the physical LF, even when CR/LF arrive in separate reads.
        return self.since(start, r"^DTR1 END [^\n]*\n", timeout, raw_text=True)


def prepare_live_read(serial):
    # Define the real read before tracing: typing a long absolute path while
    # tracing file: also captures brush's per-edit path-highlighting probes.
    # Invoke the short function during capture, preserving the actual cat/UFS
    # operation and marker without changing shell policy or capture budgets.
    serial.issue("dr() { /bin/cat /etc/mounts && echo DTRACE-RELEASE-CAT-OK; }; echo DTRACE-READ-READY",
                 r"^DTRACE-READ-READY$")
    return "dr"


def boot_leg(out, arch, label, esp, disk, token, accel=None):
    accel = accel or ("kvm" if arch == "x86_64" else "tcg")
    vars_path = out / (label + ".vars.fd")
    if arch == "x86_64":
        code = Path(os.environ.get("RAVEN_OVMF_CODE", "/usr/share/OVMF/OVMF_CODE_4M.fd"))
        var = Path(os.environ.get("RAVEN_OVMF_VARS", "/usr/share/OVMF/OVMF_VARS_4M.fd"))
        argv = gate.qemu_args(arch, accel, 4, str(esp), str(disk),
                              str(vars_path), str(code), "none")
    else:
        code = Path(os.environ.get("RAVEN_AAVMF_CODE", "/usr/share/AAVMF/AAVMF_CODE.fd"))
        var = Path(os.environ.get("RAVEN_AAVMF_VARS", "/usr/share/AAVMF/AAVMF_VARS.fd"))
        argv = [
            "qemu-system-aarch64", "-M", "virt,gic-version=2", "-cpu", "cortex-a72",
            "-m", "512M", "-smp", "4", "-nographic",
            "-semihosting-config", "enable=on,target=native",
            "-drive", f"if=pflash,format=raw,readonly=on,file={code}",
            "-drive", f"if=pflash,format=raw,file={vars_path}",
            "-drive", f"format=raw,file={esp}",
            "-global", "virtio-mmio.force-legacy=false", "-device", "virtio-rng-device",
            "-nic", "none", "-netdev", "user,id=n0",
            "-device", "virtio-net-pci,netdev=n0,disable-legacy=on",
            "-drive", f"if=none,id=ufs,format=raw,file={disk}",
            "-device", "virtio-blk-pci,drive=ufs,disable-legacy=on",
        ]
    shutil.copyfile(var, vars_path)
    record = {"argv": argv, "token": token, "accel": accel, "esp_sha256": sha(esp),
               "root_input_sha256": sha(disk), "firmware_sha256": sha(code), "result": "FAIL"}
    process = subprocess.Popen(argv, cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               stderr=subprocess.STDOUT, bufsize=0)
    serial = Serial(process)
    try:
        if label == "armed":
            # Login stays unanswered throughout this leg.
            serial.expect(r"^svcd: bootstrap plan:", 30, "pre-init")
            begin = serial.text.find("DTR1 BEGIN ")
            require(0 <= begin < serial.text.find("process: starting /init"),
                    "capture must arm before init/bootstrap")
            serial.export(0, 55)
            check_early_boot(serial.text, events(serial.text))
            require("Password:" not in serial.text, "armed leg supplied credentials")
        else:
            serial.expect(gate.LOGIN_PROMPT, 30, "login")
            serial.send("root")
            serial.expect(gate.PASSWORD_PROMPT, 5, "password")
            serial.send("raven")
            serial.expect(gate.SHELL_PROMPT, 10, "brush")
            elapsed = int((time.monotonic() - serial.started) * 1000)
            # The additional x86 TCG cell is functional coverage, not strict KVM
            # performance qualification. Its existing guest-stage deadlines still apply.
            if arch != "x86_64" or accel == "kvm":
                check_login_budget(arch, elapsed)
            record["strict_login_budget"] = arch != "x86_64" or accel == "kvm"
            record["complete_login_ms"] = elapsed
            require("kernel" in serial.seen and "loader" in serial.seen, "missing startup timestamps")
            kernel_ms = int((serial.seen["kernel"] - serial.seen["loader"]) * 1000)
            record["kernel_ms"] = kernel_ms
            if arch == "x86_64" and accel == "kvm":
                require(kernel_ms < 1000, f"kernel startup budget: {kernel_ms}ms")
            require("DTR1 " not in serial.text, "trace-off leg armed capture")
            serial.issue("/bin/ls /etc/mounts && echo DTRACE-RELEASE-LS-OK",
                         r"^DTRACE-RELEASE-LS-OK$")
            if label == "off":
                listed = serial.issue("/bin/dtrace -l", r"^2 syscall return$")
                require(re.search(r"(?m)^1 syscall entry$", listed)
                        and re.search(r"(?m)^2 syscall return$", listed), "legacy probe list changed")
                read_command = prepare_live_read(serial)
                start = len(serial.raw)
                serial.send("/bin/dtrace capture --service file --seconds 3 &")
                serial.since(start, r"^raven# ?$", 5)
                serial.since(start, r"^DTR1 BEGIN ", 5)
                serial.issue(read_command,
                             r"^DTRACE-RELEASE-CAT-OK$")
                serial.export(start, 10)
                require(re.search(r"(?m)^DTRACE-RELEASE-CAT-OK$", serial.text), "live cat failed")
                rows = events(serial.text)
                from acceptance import descends
                require(any(file["kind"] == 3 and file["peer_role"] == 1
                            and ufs["kind"] == 3 and ufs["peer_role"] == 2
                            and ufs["root"] == file["root"]
                            and descends(ufs, file, [r for r in rows if r["root"] == file["root"]])
                            for file in rows for ufs in rows),
                        "live service selection missing file/UFS")
            elif label == "invalid":
                require("dtrace: invalid or duplicate boot setting; capture disabled" in serial.text,
                        "missing invalid-token diagnostic")
        if label in ("off", "armed"):
            path = out / (label + ".serial.log")
            path.write_bytes(serial.raw)
            report_path = out / (label + "-report.log")
            code = subprocess.run([str(ROOT / "target/debug/raven-dtrace"), "report", str(path)],
                                  cwd=ROOT, capture_output=True, timeout=5)
            report_path.write_bytes(code.stdout + code.stderr)
            record["export"] = check_report(code.returncode, code.stdout.decode("utf-8", "replace"))
        record["result"] = "PASS"
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
        (out / (label + ".serial.log")).write_bytes(serial.raw)
        (out / (label + ".boot.json")).write_text(json.dumps(record, indent=2) + "\n")


def prepare_inputs(out, arch, image=None, root_disk=None):
    original = out / "installed.img"
    if image is None:
        command(out, "release-build", ["cargo", "xtask", "image", "--arch", arch,
                "--profile", "0.1.0-ufs", "--output", str(original)], 150)
        root_disk = ROOT / f"build/{arch}/0.1.0-ufs-root.img"
    else:
        require(root_disk is not None, "prepared image requires a pristine root disk")
        image, root_disk = image.resolve(), root_disk.resolve()
        require(image.is_file() and root_disk.is_file(), "missing prepared image or root disk")
        require(image != root_disk, "ESP and root disk must be distinct")
        shutil.copyfile(image, original)
    root = out / "installed.root.img"
    shutil.copyfile(root_disk, root)
    (out / "prepared-input.json").write_text(json.dumps({
        "source_image": str(image) if image is not None else "release-build.command.json",
        "source_root": str(root_disk), "esp_sha256": sha(original),
        "root_input_sha256": sha(root),
    }, indent=2) + "\n")
    return original, root


def run_boot(out, cell, image=None, root_disk=None):
    _, arch, topology = cell.split("-")
    accel = "kvm" if topology == "kvm4" else "tcg"
    original, root = prepare_inputs(out, arch, image, root_disk)
    offset = esp_offset(original)
    config = out / "installed.boot.toml"
    command(out, "extract-config", ["mcopy", "-i", f"{original}@@{offset}",
            "::/raven/boot.toml", str(config)], 5)
    source = config.read_text()
    binaries = {}
    for name in ("kernel.elf", "initfs.img"):
        target = out / ("installed." + name)
        command(out, "extract-" + name, ["mcopy", "-i", f"{original}@@{offset}",
                "::/raven/" + name, str(target)], 5)
        binaries[name] = sha(target)
    original_root = sha(root)
    tokens = [("off", ""), ("armed", "dtrace=boot-fs,45")]
    if arch == "x86_64":
        tokens.append(("invalid", "dtrace=boot-fs,invalid"))
    tokens.append(("removed", ""))
    for label, token in tokens:
        esp, disk = out / (label + ".img"), out / (label + ".root.img")
        shutil.copyfile(original, esp)
        shutil.copyfile(root, disk)
        cfg = out / (label + ".boot.toml")
        cfg.write_text(boot_config(source, token))
        command(out, label + "-config", ["mcopy", "-o", "-i", f"{esp}@@{offset}",
                str(cfg), "::/raven/boot.toml"], 5)
        for name, expected in binaries.items():
            path = out / (label + "." + name)
            command(out, label + "-verify-" + name, ["mcopy", "-i", f"{esp}@@{offset}",
                    "::/raven/" + name, str(path)], 5)
            require(sha(path) == expected, "activation changed installed " + name)
        require(sha(disk) == original_root, "boot pair changed root input")
        boot_leg(out, arch, label, esp, disk, token, accel)
    (out / "same-image.json").write_text(json.dumps({
        "esp_partition_offset": offset, "binaries": binaries,
        "root_input_sha256": original_root, "config_only_tokens": tokens,
    }, indent=2) + "\n")
