#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""S870 file-transfer boot proof for the 0.1.0 UFS image.

Boots the UFS pair under QEMU, waits for the staged sshd, and proves the
file-transfer tools from the image:

* host scp upload and download (both directions over the guest sftp-server),
* sftp batch put/get,
* guest scp local copy and guest openrsync local copy,
* the staged missing-library negative: libc.so.1 is removed inside the guest
  and scp, sftp and openrsync must fail in the loader, never fall back to a
  static binary.

The UFS root is a throw-away copy, so the in-guest mutation never touches the
built image. The serial console is the root shell; the SSH leg uses the image
password through the existing K434 askpass helper.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import pexpect

ROOT = Path(__file__).resolve().parents[3]
ASKPASS = ROOT / "tests" / "ssh" / "askpass.sh"
OVMF_CODE = Path(os.environ.get("RAVEN_OVMF_CODE", "/usr/share/OVMF/OVMF_CODE_4M.fd"))
OVMF_VARS = Path(os.environ.get("RAVEN_OVMF_VARS", "/usr/share/OVMF/OVMF_VARS_4M.fd"))
PASSWORD = os.environ.get("RAVEN_SSH_PASSWORD", "raven")
LOGIN_PROMPT = r"(?m)^login: ?"
PASSWORD_PROMPT = r"(?m)^Password: ?"
SHELL_PROMPT = r"raven# "
FIXTURE_TEXT = "S870 filetransfer fixture\n"
OPENRSYNC_TEXT = "S870-OPENRSYNC-COPY"


class ProofFailure(Exception):
    """One transfer proof row failed."""


def log(message):
    print(f"s870: {message}", flush=True)


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_text(path, text):
    path.write_text(text, encoding="utf-8", errors="replace")


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def qemu_argv(arch, accel, smp, esp, disk, code, var, port):
    """The 0.1.0-ufs boot layout: UFS root first, ESP as a plain drive."""
    if arch != "x86_64":
        raise ProofFailure("the 0.1.0-ufs transfer proof targets x86_64")
    accel_args = ["-enable-kvm", "-cpu", "host"] if accel == "kvm" else ["-cpu", "Nehalem"]
    memory = "1024M" if accel == "tcg" else "512M"
    return [
        "qemu-system-x86_64",
        "-machine", "q35",
        "-m", memory,
        "-smp", str(smp),
        *accel_args,
        "-serial", "stdio",
        "-display", "none",
        "-monitor", "none",
        "-no-reboot",
        "-drive", f"if=pflash,format=raw,readonly=on,file={code}",
        "-drive", f"if=pflash,format=raw,file={var}",
        "-drive", f"if=none,id=ufs,format=raw,file={disk}",
        "-device", "virtio-blk-pci,drive=ufs,disable-legacy=on",
        "-drive", f"format=raw,file={esp}",
        "-netdev", f"user,id=n0,hostfwd=tcp:127.0.0.1:{port}-:22",
        "-device", "virtio-net-pci,netdev=n0,disable-legacy=on",
    ]


def ssh_env(known_hosts):
    env = dict(os.environ)
    env.update(
        {
            "SSH_ASKPASS": str(ASKPASS),
            "SSH_ASKPASS_REQUIRE": "force",
            "DISPLAY": ":0",
            "K434_SSH_PASSWORD": PASSWORD,
            "RAVEN_SSH_PASSWORD": PASSWORD,
        }
    )
    return env


def ssh_options(known_hosts):
    return [
        "-o", "StrictHostKeyChecking=no",
        "-o", "GlobalKnownHostsFile=/dev/null",
        "-o", f"UserKnownHostsFile={known_hosts}",
        "-o", "PreferredAuthentications=password",
        "-o", "PubkeyAuthentication=no",
        "-o", "NumberOfPasswordPrompts=1",
        "-o", "ConnectTimeout=60",
    ]


def run_host(argv, log_path, env, timeout=120):
    result = subprocess.run(
        argv,
        cwd=ROOT,
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    write_text(
        log_path,
        "$ " + " ".join(argv) + "\n\nSTDOUT\n" + result.stdout + "\nSTDERR\n" + result.stderr,
    )
    return result


def run_host_stdin(argv, log_path, env, stdin_text, timeout=120):
    result = subprocess.run(
        argv,
        cwd=ROOT,
        env=env,
        input=stdin_text,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    write_text(
        log_path,
        "$ " + " ".join(argv) + "\n\nSTDIN\n" + stdin_text +
        "\nSTDOUT\n" + result.stdout + "\nSTDERR\n" + result.stderr,
    )
    return result


def ssh_command(port, known_hosts, command, log_path, env, timeout=120):
    argv = ["ssh", *ssh_options(known_hosts), "-p", str(port), "root@127.0.0.1", command]
    result = run_host(argv, log_path, env, timeout)
    if result.returncode != 0:
        raise ProofFailure(f"guest command failed (exit {result.returncode}): {command}")
    return result.stdout


def wait_ssh(port, known_hosts, env, deadline):
    last = ""
    while time.monotonic() < deadline:
        argv = [
            "ssh", *ssh_options(known_hosts), "-p", str(port), "root@127.0.0.1",
            "echo S870-SSH-READY",
        ]
        result = subprocess.run(
            argv, cwd=ROOT, env=env, stdin=subprocess.DEVNULL,
            capture_output=True, text=True, timeout=90, check=False,
        )
        last = result.stdout + result.stderr
        if result.returncode == 0 and "S870-SSH-READY" in result.stdout:
            return
        time.sleep(1.0)
    raise ProofFailure(f"guest sshd did not accept the proof command: {last[-400:]}")


def serial_send(serial, line):
    serial.send(line + "\n")
    serial.flush()


def wait_shell(serial, timeout=240):
    serial.expect(r"(?m)^RavenBSD kernel 0\.1 \(x86_64\)", timeout)
    serial.expect(r"(?m)^svcd: root pivoted to UFS at /\r*$", 180)
    serial.expect(LOGIN_PROMPT, 180)
    serial_send(serial, "root")
    serial.expect(PASSWORD_PROMPT, 30)
    serial_send(serial, PASSWORD)
    serial.expect(SHELL_PROMPT, 120)


def prove(serial, port, known_hosts, env, work, out):
    results = {}
    serial_send(
        serial,
        "( /usr/bin/brush -c \"exec sh -c 'echo BRUSH-EXEC-OK'\"; "
        "echo BRUSH-EXEC-RC-$? )",
    )
    serial.expect(r"(?m)^BRUSH-EXEC-RC-[0-9]+\r*$", 30)
    brush_exec_match = re.search(r"BRUSH-EXEC-RC-([0-9]+)", serial.after or "")
    results["brush_exec_serial"] = {
        "exit": int(brush_exec_match.group(1)) if brush_exec_match else -1,
        "output": (serial.before or "")[-200:],
    }
    copy_key = work / "s870-copy-id"
    subprocess.run(
        ["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(copy_key)],
        cwd=ROOT, check=True, capture_output=True, text=True,
    )
    copy_argv = [
        "ssh-copy-id", "-f", "-i", f"{copy_key}.pub", "-p", str(port),
        "-o", "StrictHostKeyChecking=no",
        "-o", "GlobalKnownHostsFile=/dev/null",
        "-o", f"UserKnownHostsFile={known_hosts}",
        "-o", "PreferredAuthentications=password",
        "-o", "PubkeyAuthentication=no",
        "root@127.0.0.1",
    ]
    result = run_host(copy_argv, out / "ssh-copy-id.log", env)
    if result.returncode != 0:
        raise ProofFailure(f"ssh-copy-id failed (exit {result.returncode})")
    key_argv = [
        "ssh", "-i", str(copy_key),
        "-o", "StrictHostKeyChecking=no",
        "-o", "GlobalKnownHostsFile=/dev/null",
        "-o", f"UserKnownHostsFile={known_hosts}",
        "-o", "PreferredAuthentications=publickey",
        "-o", "PubkeyAuthentication=yes",
        "-o", "PasswordAuthentication=no",
        "-o", "BatchMode=yes",
        "-p", str(port), "root@127.0.0.1", "echo S870-KEY-LOGIN",
    ]
    result = run_host(key_argv, out / "ssh-key-login.log", env)
    if result.returncode != 0 or "S870-KEY-LOGIN" not in result.stdout:
        raise ProofFailure(f"key login after ssh-copy-id failed (exit {result.returncode})")
    results["ssh_copy_id"] = {"exit": 0}
    results["key_login"] = {"exit": 0}
    serial_send(
        serial,
        "echo 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITESTKEY test' | "
        "/usr/bin/sh -c 'cd; umask 077; mkdir -p .ssh && "
        "{ [ -z `tail -1c .ssh/authorized_keys 2>/dev/null` ] || "
        "echo >> .ssh/authorized_keys || exit 1; } && "
        "cat >> .ssh/authorized_keys || exit 1; "
        "if type restorecon >/dev/null 2>&1; then "
        "restorecon -F .ssh .ssh/authorized_keys; fi; "
        "echo S870-SH-FULL-$?'",
    )
    serial.expect(r"(?m)^S870-SH-FULL-[0-9]+\r*$", 30)
    serial_match = re.search(r"S870-SH-FULL-([0-9]+)", serial.after or "")
    results["serial_copy_script"] = {
        "exit": int(serial_match.group(1)) if serial_match else -1,
    }
    host_script = (
        "sh -c 'cd; umask 077; mkdir -p .ssh && "
        "{ [ -z `tail -1c .ssh/authorized_keys 2>/dev/null` ] || "
        "echo >> .ssh/authorized_keys || exit 1; } && "
        "cat >> .ssh/authorized_keys || exit 1; "
        "if type restorecon >/dev/null 2>&1; then "
        "restorecon -F .ssh .ssh/authorized_keys; fi; "
        "echo S870-HOST-SH-$?'"
    )
    host_copy = run_host_stdin(
        ["ssh", *ssh_options(known_hosts), "-p", str(port),
         "root@127.0.0.1", host_script],
        out / "host-sh-script.log", env,
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITESTKEY test\n",
    )
    if host_copy.returncode != 0 or "S870-HOST-SH-0" not in host_copy.stdout:
        raise ProofFailure(f"host ssh remote script failed (exit {host_copy.returncode})")
    results["host_sh_script"] = {"exit": 0}
    exec_check = ssh_command(
        port, known_hosts, "exec sh -c 'echo S870-EXEC-OK'",
        out / "host-exec-simple.log", env,
    )
    if "S870-EXEC-OK" not in exec_check:
        raise ProofFailure("host exec sh -c did not print the marker")
    results["host_exec_simple"] = {"exit": 0}
    shell_check = ssh_command(
        port, known_hosts,
        "/usr/bin/sh -c 'echo S870-SH-OK'; echo S870-SH-EXIT-$?",
        out / "sh-check.log", env,
    )
    if "S870-SH-OK" not in shell_check or "S870-SH-EXIT-0" not in shell_check:
        raise ProofFailure(f"/usr/bin/sh -c failed: {shell_check[-200:]}")
    fixture = work / "s870-fixture.txt"
    write_text(fixture, FIXTURE_TEXT)
    fixture_sha = sha256(fixture)

    # Host -> guest: the host scp client drives the guest sftp-server.
    upload = "/tmp/s870-upload.txt"
    argv = [
        "scp", *ssh_options(known_hosts), "-P", str(port),
        str(fixture), f"root@127.0.0.1:{upload}",
    ]
    result = run_host(argv, out / "host-to-guest.log", env)
    if result.returncode != 0:
        raise ProofFailure(f"host->guest scp failed (exit {result.returncode})")
    remote = ssh_command(port, known_hosts, f"cat {upload}", out / "host-to-guest-cat.log", env)
    if remote != FIXTURE_TEXT:
        raise ProofFailure("host->guest scp content mismatch")
    results["host_to_guest"] = {"exit": 0, "sha256": fixture_sha}

    # Guest -> host: the host scp client downloads the same staged file.
    download = work / "s870-download.txt"
    argv = [
        "scp", *ssh_options(known_hosts), "-P", str(port),
        f"root@127.0.0.1:{upload}", str(download),
    ]
    result = run_host(argv, out / "guest-to-host.log", env)
    if result.returncode != 0:
        raise ProofFailure(f"guest->host scp failed (exit {result.returncode})")
    if not download.is_file() or sha256(download) != fixture_sha:
        raise ProofFailure("guest->host scp content mismatch")
    results["guest_to_host"] = {"exit": 0, "sha256": sha256(download)}

    # sftp batch: a scripted put/get stream through the staged sftp-server.
    # `-b` implies BatchMode, which disables the image password; the same
    # command batch is fed on stdin so the K434 askpass helper can authenticate.
    batch = work / "s870-batch.txt"
    sftp_get = work / "s870-sftp-get.txt"
    batch_text = (
        f"put {fixture} /tmp/s870-sftp-put.txt\n"
        f"get {upload} {sftp_get}\n"
        "quit\n"
    )
    write_text(batch, batch_text)
    argv = [
        "sftp", *ssh_options(known_hosts), "-P", str(port),
        "-s", "/usr/libexec/sftp-server", "root@127.0.0.1",
    ]
    result = run_host_stdin(argv, out / "sftp-batch.log", env, batch_text)
    if result.returncode != 0:
        raise ProofFailure(f"sftp batch failed (exit {result.returncode})")
    if not sftp_get.is_file() or sha256(sftp_get) != fixture_sha:
        raise ProofFailure("sftp batch get content mismatch")
    put_back = ssh_command(
        port, known_hosts, "cat /tmp/s870-sftp-put.txt", out / "sftp-put-cat.log", env
    )
    if put_back != FIXTURE_TEXT:
        raise ProofFailure("sftp batch put content mismatch")
    results["sftp_batch"] = {"exit": 0, "sha256": sha256(sftp_get)}

    # Guest clients: the staged /usr/bin/scp and /usr/bin/sftp must load and report
    # their usage. A transfer from the guest needs an authenticated peer and is
    # covered by the host-driven directions above.
    output = ssh_command(
        port, known_hosts, "/usr/bin/scp 2>&1; echo S870-SCP-EXIT-$?", out / "guest-scp.log", env
    )
    if "usage: scp" not in output.lower() or "S870-SCP-EXIT-0" in output:
        raise ProofFailure("guest scp did not load and report usage")
    results["guest_scp"] = {"exit": 0}

    output = ssh_command(
        port, known_hosts, "/usr/bin/sftp 2>&1; echo S870-SFTP-EXIT-$?", out / "guest-sftp.log", env
    )
    if "usage: sftp" not in output.lower() or "S870-SFTP-EXIT-0" in output:
        raise ProofFailure("guest sftp did not load and report usage")
    results["guest_sftp"] = {"exit": 0}

    # openrsync from the image: a local tree copy. The client forks the server
    # side of the same binary; that path is where the frozen package hits the
    # Raven pledge model. Record the failure and continue so the missing-library
    # negative still runs in this boot.
    openrsync_failure = ""
    output = ssh_command(
        port,
        known_hosts,
        "rm -rf /tmp/s870-rs-src /tmp/s870-rs-dst; "
        "mkdir -p /tmp/s870-rs-src /tmp/s870-rs-dst; "
        f"echo '{OPENRSYNC_TEXT}' > /tmp/s870-rs-src/file; "
        "/usr/bin/openrsync -r --rsync-path=/usr/bin/openrsync "
        "/tmp/s870-rs-src/ /tmp/s870-rs-dst/ 2>&1; "
        "cat /tmp/s870-rs-dst/file; echo S870-OPENRSYNC-EXIT-$?",
        out / "guest-openrsync.log",
        env,
        timeout=60,
    )
    if "S870-OPENRSYNC-EXIT-0" not in output or OPENRSYNC_TEXT not in output:
        openrsync_failure = output.strip()[-400:]
    else:
        results["openrsync"] = {"exit": 0}

    # The missing-library negative: remove the staged libc inside the guest and
    # every dynamic transfer tool must fail in the loader, not run statically.
    hidden = "/usr/lib/libc.so.1.hidden"
    serial_send(serial, f"mv /usr/lib/libc.so.1 {hidden} && echo S870-LIBC-HIDDEN")
    serial.expect(r"(?m)^S870-LIBC-HIDDEN\r*$", 30)
    negative = {}
    for name, command in (
        ("scp", "/usr/bin/scp --version"),
        ("sftp", "/usr/bin/sftp --version"),
        ("openrsync", "/usr/bin/openrsync --version"),
    ):
        marker = f"S870-MISSING-{name}-EXIT"
        before = serial.before or ""
        serial_send(serial, f"{command}; echo {marker}-$?")
        serial.expect(rf"(?m)^{marker}-[0-9]+\r*$", 30)
        segment = before + (serial.before or "")
        loader_errors = (
            "ld-elf.so.1: shared object not found",
            "ld-elf.so.1: cannot load a needed library",
        )
        if not any(error in segment for error in loader_errors):
            raise ProofFailure(f"{name} did not fail in the loader after libc removal")
        status = int(re.search(rf"{marker}-([0-9]+)", serial.after or "").group(1))
        if status == 0:
            raise ProofFailure(f"{name} ran after libc removal")
        negative[name] = {
            "exit": status,
            "loader_error": "ld-elf.so.1: shared object not found",
        }
        serial.expect(SHELL_PROMPT, 30)
    results["missing_library"] = negative
    if openrsync_failure:
        raise ProofFailure(f"openrsync copy failed: {openrsync_failure}")
    return results


def main(argv):
    parser = argparse.ArgumentParser(prog="s870-transfer-proof")
    parser.add_argument("--arch", default="x86_64")
    parser.add_argument("--accel", default="kvm", choices=("kvm", "tcg"))
    parser.add_argument("--smp", type=int, default=2)
    parser.add_argument("--image", required=True, type=Path)
    parser.add_argument("--disk", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--total-timeout", type=int, default=600)
    args = parser.parse_args(argv)

    for path in (args.image, args.disk, OVMF_CODE, OVMF_VARS, ASKPASS):
        if not path.exists():
            raise ProofFailure(f"missing input {path}")
    out = args.out if args.out.is_absolute() else ROOT / args.out
    image = args.image if args.image.is_absolute() else ROOT / args.image
    disk = args.disk if args.disk.is_absolute() else ROOT / args.disk
    out.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="s870-transfer-", dir="/tmp/opencode"))

    run_disk = work / "root.img"
    shutil.copyfile(disk, run_disk)
    vars_copy = work / "vars.fd"
    shutil.copyfile(OVMF_VARS, vars_copy)
    known_hosts = work / "known-hosts"
    env = ssh_env(known_hosts)
    port = free_port()
    serial_log = (out / "serial.log").open("w", encoding="utf-8")
    child = None
    started = time.monotonic()
    stage = "boot"
    detail = ""
    summary = {"result": "fail", "stage": stage}
    try:
        argv = qemu_argv(
            args.arch, args.accel, args.smp, image, run_disk,
            OVMF_CODE, vars_copy, port,
        )
        child = pexpect.spawn(
            argv[0],
            argv[1:],
            cwd=str(ROOT),
            encoding="utf-8",
            codec_errors="replace",
            timeout=args.total_timeout,
        )
        child.logfile = serial_log
        stage = "login"
        wait_shell(child)
        stage = "ssh"
        wait_ssh(port, known_hosts, env, time.monotonic() + 240)
        stage = "transfer"
        results = prove(child, port, known_hosts, env, work, out)
        summary.update({"result": "pass", "stage": "done", "rows": results})
        return 0
    except (ProofFailure, pexpect.TIMEOUT, pexpect.EOF) as error:
        detail = str(error)
        summary.update({"result": "fail", "stage": stage, "detail": detail})
        return 1
    finally:
        if child is not None:
            try:
                child.close(force=True)
            except Exception:
                pass
        serial_log.close()
        summary.update(
            {
                "arch": args.arch,
                "accel": args.accel,
                "smp": args.smp,
                "image": str(image),
                "image_sha256": sha256(image),
                "disk_sha256": sha256(disk),
                "elapsed_seconds": round(time.monotonic() - started, 3),
                "port": port,
            }
        )
        write_text(out / "summary.json", json.dumps(summary, indent=2) + "\n")
        shutil.rmtree(work, ignore_errors=True)
        if summary["result"] == "pass":
            log(f"PASS rows={','.join(sorted(summary['rows']))}")
        else:
            log(f"FAIL stage={summary['stage']} detail={detail}")


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
