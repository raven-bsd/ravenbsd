#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""x86 firmware and preloader stage harness.

Boots one RavenBSD x86_64 image under QEMU, timestamps the serial stream from the host
monotonic clock and reports the separated intervals: QEMU process initialisation, OVMF/platform
initialisation, boot selection, loader entry, kernel banner, login and brush. The S85i stage
names (`firmware`, `loader`, `kernel`, `services`, `getty`, `login_abs`, `login_to_password`,
`password`, `auth`, `total`) keep their existing definitions.

Two boot configurations are measured:

  current    QEMU's q35 default devices, so OVMF enumerates the SATA DVD entry before the disk
  disk-first `-nodefaults -boot order=d`, no CD-ROM device, so only the disk is enumerated

The harness never changes the product image. It records the image and OVMF hashes with every
run and keeps the raw serial log.
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import time

import parser

QEMU = "qemu-system-x86_64"
DEFAULT_CODE = "/usr/share/OVMF/OVMF_CODE_4M.fd"
DEFAULT_VARS = "/usr/share/OVMF/OVMF_VARS_4M.fd"
STAGE_KEYS = (
    "qemu_init",
    "ovmf",
    "boot_select",
    "firmware",
    "loader",
    "kernel",
    "services",
    "getty",
    "login_abs",
    "login_to_password",
    "password",
    "auth",
    "total",
)


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def ovmf_version():
    try:
        return subprocess.check_output(
            ["dpkg-query", "-W", "-f=${Version}", "ovmf"], text=True, stderr=subprocess.DEVNULL
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        return "unknown"


def qemu_version():
    try:
        return subprocess.check_output([QEMU, "--version"], text=True).splitlines()[0].strip()
    except (OSError, subprocess.CalledProcessError):
        return "unknown"


def read_load():
    try:
        with open("/proc/loadavg", encoding="ascii") as handle:
            return handle.read().split()[0]
    except OSError:
        return "unknown"


def qemu_argv(args, image, vars_file, sock_path):
    argv = [
        QEMU,
        "-machine",
        "q35",
        "-m",
        "512M",
        "-smp",
        str(args.smp),
        "-serial",
        "unix:%s,server=on,wait=off" % sock_path,
        "-display",
        "none",
        "-monitor",
        "none",
        "-no-reboot",
    ]
    if args.mode == "disk-first":
        argv.extend(["-nodefaults", "-boot", "order=d"])
    if args.accel == "kvm":
        argv.extend(["-enable-kvm", "-cpu", "host"])
    argv.extend(
        [
            "-drive",
            "if=pflash,format=raw,readonly=on,file=%s" % args.ovmf_code,
            "-drive",
            "if=pflash,format=raw,file=%s" % vars_file,
            "-drive",
            "format=raw,file=%s" % image,
            "-device",
            "isa-debug-exit,iobase=0xf4,iosize=0x04",
            "-nic",
            "none",
            "-netdev",
            "user,id=n0",
            "-device",
            "virtio-net-pci,netdev=n0,disable-legacy=on",
        ]
    )
    return argv


def run_once(args, image, vars_file, run_number, out_dir):
    sock_path = os.path.join(out_dir, "serial-%d.sock" % run_number)
    try:
        os.unlink(sock_path)
    except FileNotFoundError:
        pass
    log_path = os.path.join(out_dir, "run-%d.log" % run_number)
    events = []
    data = bytearray()
    line_buf = b""
    load_before = read_load()
    start = time.monotonic_ns()
    proc = subprocess.Popen(
        qemu_argv(args, image, vars_file, sock_path),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    sock = None
    connect_ns = None
    for _ in range(2000):
        try:
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            sock.connect(sock_path)
            connect_ns = time.monotonic_ns()
            break
        except OSError:
            sock = None
            if proc.poll() is not None:
                break
            time.sleep(0.005)
    if sock is None or connect_ns is None:
        proc.terminate()
        proc.wait()
        raise parser.StageError("cannot connect to QEMU serial socket")

    sock.settimeout(0.01)
    deadline = start + args.timeout * 1_000_000_000
    sent_login = False
    sent_password = False
    reason = "no brush prompt"
    try:
        with open(log_path, "wb") as log:
            while True:
                if time.monotonic_ns() >= deadline:
                    reason = "timeout"
                    break
                try:
                    chunk = sock.recv(8192)
                except socket.timeout:
                    continue
                except OSError:
                    reason = "serial closed"
                    break
                if not chunk:
                    reason = "QEMU exited"
                    break
                now = time.monotonic_ns()
                log.write(chunk)
                log.flush()
                data.extend(chunk)
                line_buf += chunk
                while b"\n" in line_buf:
                    raw, line_buf = line_buf.split(b"\n", 1)
                    events.append((now, raw))
                if line_buf:
                    # Login and brush prompts are not newline-terminated; keep the partial line
                    # with its arrival time so the stage parser sees the first occurrence.
                    events.append((now, line_buf))
                if not sent_login and b"login:" in data:
                    sock.sendall(b"root\n")
                    sent_login = True
                if not sent_password and re.search(rb"(?i)password:", data) is not None:
                    sock.sendall(b"raven\n")
                    sent_password = True
                if b"raven# " in data:
                    break
    finally:
        sock.close()
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()

    if b"raven# " not in data:
        raise parser.StageError(reason)
    if not sent_login or not sent_password:
        raise parser.StageError("login dialogue did not complete")

    stages = parser.compute_stages(start, connect_ns, events, args.mode)
    stages["run"] = run_number
    stages["load_before"] = load_before
    stages["load_after"] = read_load()
    stages["log"] = log_path
    return stages


def mutation_events(scenario):
    """Return the controlled serial events for one negative harness check."""
    base = [
        (1_000_000, ""),
        (2_000_000, 'BdsDxe: loading Boot0001 "UEFI QEMU HARDDISK QM00001 " from PciRoot(0x0)'),
        (3_000_000, 'BdsDxe: starting Boot0001 "UEFI QEMU HARDDISK QM00001 " from PciRoot(0x0)'),
        (400_000_000, "loader: RavenBSD loader 0.1 (x86_64)"),
        (900_000_000, "RavenBSD kernel 0.1 (x86_64) e32e4d739 "),
        (910_000_000, "svcd: bootstrap plan: logd pcid devd"),
        (1_300_000_000, "svcd: getty up"),
        (1_400_000_000, "login:"),
        (1_450_000_000, "Password:"),
        (1_500_000_000, "raven# "),
    ]
    if scenario == "failed-dvd":
        base.insert(
            1,
            (
                1_500_000,
                'BdsDxe: failed to load Boot0001 "UEFI QEMU DVD-ROM QM00005 " '
                "from PciRoot(0x0): Not Found",
            ),
        )
    elif scenario == "fixed-timestamp":
        base = [(1_000_000, text) for _, text in base]
    return base


def run_mutation(scenario):
    connect = 0 if scenario == "fixed-timestamp" else 1_000_000
    try:
        parser.compute_stages(0, connect, mutation_events(scenario), "disk-first")
    except parser.StageError as error:
        print("x86-preloader: mutation %s rejected: %s" % (scenario, error))
        return 0
    print("x86-preloader: mutation %s was NOT rejected" % scenario, file=sys.stderr)
    return 1


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--image", default="build/boot-gate/x86_64-release.img")
    ap.add_argument("--accel", choices=("kvm", "tcg"), default="kvm")
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--smp", type=int, default=4)
    ap.add_argument("--mode", choices=("current", "disk-first"), default="disk-first")
    ap.add_argument("--timeout", type=float, default=120.0)
    ap.add_argument("--out", default="build/x86-preloader")
    ap.add_argument("--ovmf-code", default=os.environ.get("RAVEN_OVMF_CODE", DEFAULT_CODE))
    ap.add_argument("--ovmf-vars", default=os.environ.get("RAVEN_OVMF_VARS", DEFAULT_VARS))
    ap.add_argument(
        "--mutation",
        choices=("none", "fixed-timestamp", "failed-dvd"),
        default="none",
    )
    args = ap.parse_args()

    if args.mutation != "none":
        return run_mutation(args.mutation)
    if not os.path.isfile(args.image):
        ap.error("image not found: %s" % args.image)
    if not os.path.isfile(args.ovmf_code) or not os.path.isfile(args.ovmf_vars):
        ap.error("OVMF firmware not found; set RAVEN_OVMF_CODE/RAVEN_OVMF_VARS")
    if args.runs < 1:
        ap.error("--runs must be at least 1")
    if args.accel == "kvm" and not os.access("/dev/kvm", os.R_OK | os.W_OK):
        ap.error("/dev/kvm is not readable/writable; use --accel tcg")

    os.makedirs(args.out, exist_ok=True)
    meta = {
        "image": args.image,
        "image_sha256": sha256(args.image),
        "ovmf_code": args.ovmf_code,
        "ovmf_code_sha256": sha256(args.ovmf_code),
        "ovmf_vars": args.ovmf_vars,
        "ovmf_vars_sha256": sha256(args.ovmf_vars),
        "ovmf_version": ovmf_version(),
        "qemu_version": qemu_version(),
        "accel": args.accel,
        "smp": args.smp,
        "mode": args.mode,
        "runs": args.runs,
    }
    print(
        "x86-preloader: image=%s sha256=%s accel=%s smp=%s mode=%s runs=%s ovmf=%s"
        % (
            args.image,
            meta["image_sha256"],
            args.accel,
            args.smp,
            args.mode,
            args.runs,
            meta["ovmf_version"],
        )
    )

    results = []
    with tempfile.TemporaryDirectory(prefix="x86-preloader.") as tmp:
        for run in range(1, args.runs + 1):
            vars_file = os.path.join(tmp, "vars-%d.fd" % run)
            shutil.copyfile(args.ovmf_vars, vars_file)
            try:
                stages = run_once(args, args.image, vars_file, run, args.out)
            except parser.StageError as error:
                print(
                    "x86-preloader: FAIL run=%d %s" % (run, error),
                    file=sys.stderr,
                )
                return 1
            results.append(stages)
            with open(os.path.join(args.out, "run-%d.json" % run), "w", encoding="utf-8") as out:
                json.dump(stages, out, indent=2, sort_keys=True)
                out.write("\n")
            print(
                "x86-preloader: run=%d qemu_init_ms=%s ovmf_ms=%s boot_select_ms=%s "
                "firmware_ms=%s loader_ms=%s kernel_ms=%s services_ms=%s getty_ms=%s "
                "login_ms=%s login_to_password_ms=%s password_ms=%s auth_ms=%s total_ms=%s "
                "dvd_attempts=%d disk_first=%s load=%s->%s kernel_id=%s"
                % (
                    run,
                    "%.1f" % stages["qemu_init"],
                    "%.1f" % stages["ovmf"],
                    "%.1f" % stages["boot_select"],
                    "%.1f" % stages["firmware"],
                    "%.1f" % stages["loader"],
                    "%.1f" % stages["kernel"],
                    "%.1f" % stages["services"],
                    "%.1f" % stages["getty"],
                    "%.1f" % stages["login_abs"],
                    "%.1f" % stages["login_to_password"],
                    "%.1f" % stages["password"],
                    "%.1f" % stages["auth"],
                    "%.1f" % stages["total"],
                    stages["dvd_attempts"],
                    "yes" if stages["disk_first_entry"] else "no",
                    stages["load_before"],
                    stages["load_after"],
                    stages["kernel_id"],
                )
            )

    summary = {key: statistics.median([row[key] for row in results]) for key in STAGE_KEYS}
    summary["dvd_attempts"] = sum(row["dvd_attempts"] for row in results)
    summary["disk_first_entry"] = all(row["disk_first_entry"] for row in results)
    summary["kernel_id"] = results[-1]["kernel_id"]
    summary.update(meta)
    with open(os.path.join(args.out, "summary.json"), "w", encoding="utf-8") as out:
        json.dump({"meta": meta, "stages": summary, "runs": results}, out, indent=2, sort_keys=True)
        out.write("\n")
    print(
        "x86-preloader: p50 "
        + " ".join("%s_ms=%.1f" % (key, summary[key]) for key in STAGE_KEYS)
        + " dvd_attempts=%d" % summary["dvd_attempts"]
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
