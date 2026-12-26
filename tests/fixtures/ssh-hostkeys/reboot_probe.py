#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""K705 two-boot host-key and sshd readiness probe.

Boots the 0.1.0 UFS image twice on the same writable UFS root. The first boot
creates ``/etc/ssh/ssh_host_ed25519_key``; the second boot starts from the key
the first boot wrote. On each boot the probe waits for a real host SSH login,
then reads the exact ``svcctl`` state of ``ssh-hostkeys`` and ``sshd`` and the
host-key fingerprint. The second boot must keep the same fingerprint and must
show the one-shot in its terminal success state with sshd running.

The console is not touched between login and the SSH result: the host-key
one-shot reads its overwrite confirmation from the console when it is invoked
on an existing key, so early probe input would answer that prompt and hide the
defect instead of measuring it.
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time

KERNEL = r"^RavenBSD kernel 0\.1 \(x86_64\)"
ROOT_PIVOTED = r"^svcd: root pivoted to UFS at /$"
LOGIN_PROMPT = r"(?m)^login: ?"
PASSWORD_PROMPT = r"(?m)^Password: ?"
SHELL_PROMPT = r"(?m)^raven# ?"
STATUS_PROMPT = r"(?m)^__K705_STATUS__$"
FINGERPRINT_PROMPT = r"(?m)^__K705_FP__$"
SSH_MARKER = "K705-SSH-OK"
SSH_USER = "raven"
SSH_PASSWORD = "raven"
STATUS_LINE = re.compile(r"^(ssh-hostkeys|sshd) (\S+) (\d+)$", re.MULTILINE)
FINGERPRINT = re.compile(r"^\d+ SHA256:[A-Za-z0-9+/=]+ .+$", re.MULTILINE)


def load_gate(root):
    """Import the in-tree 0.1.0 UFS gate driver for QEMU and SSH helpers."""
    path = os.path.join(root, "tests/boot/0.1.0-ufs-gate")
    if path not in sys.path:
        sys.path.insert(0, path)
    import gate  # noqa: E402 - resolved from the product tree at runtime

    return gate


def last_status(text, name):
    """Return the last ``svcctl`` state spelling for ``name``, or None."""
    found = [match for match in STATUS_LINE.finditer(text) if match.group(1) == name]
    return found[-1].group(2) if found else None


def last_fingerprint(text):
    found = FINGERPRINT.findall(text)
    return found[-1] if found else None


def ssh_ready(gate, port, accel, timeout):
    """Wait for a real host SSH command, returning (exit, output)."""
    deadline = time.monotonic() + timeout
    attempt = gate.ssh_attempt_timeout(accel)
    output = ""
    while time.monotonic() < deadline:
        code, output = gate.host_ssh(port, SSH_PASSWORD, "echo " + SSH_MARKER, attempt, attempt)
        if code == 0 and SSH_MARKER in output:
            return code, output.strip()
        time.sleep(0.5)
    return None, output.strip()


def run_boot(gate, args, tag, disk):
    """Boot once and return the measured service/SSH/key result."""
    out = args.out
    vars_path = os.path.join(out, f"vars-{tag}.fd")
    serial_path = os.path.join(out, f"serial-{tag}.log")
    shutil.copyfile(gate.OVMF_VARS, vars_path)
    port = gate.pick_host_port()
    argv = gate.qemu_args(args.arch, args.accel, args.smp, args.esp, disk,
                          vars_path, gate.OVMF_CODE, "none", port)
    print(f"k705: boot={tag} accel={args.accel} smp={args.smp} port={port}", flush=True)
    process = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               stderr=subprocess.STDOUT, bufsize=0)
    serial = gate.Serial(process, args.boot_timeout)
    result = {
        "boot": tag,
        "boot_to_login_ms": None,
        "sshd": None,
        "ssh-hostkeys": None,
        "fingerprint": None,
        "ssh": {"exit": None, "output": ""},
        "sshd_log_tail": None,
        "qemu_exit": None,
        "error": None,
    }
    started = time.monotonic()
    try:
        serial.expect(KERNEL, 120, "boot")
        serial.expect(ROOT_PIVOTED, 120, "ufs-mount")
        serial.expect(LOGIN_PROMPT, 120, "login")
        serial.send("root")
        serial.expect(PASSWORD_PROMPT, 30, "login")
        serial.send(SSH_PASSWORD)
        serial.expect(SHELL_PROMPT, 60, "session")
        result["boot_to_login_ms"] = int(round((time.monotonic() - started) * 1000))

        ssh_exit, ssh_output = ssh_ready(gate, port, args.accel, args.ssh_timeout)
        result["ssh"] = {"exit": ssh_exit, "output": ssh_output[-400:]}

        if ssh_exit is not None:
            serial.send("/usr/bin/ssh-keygen -l -f /etc/ssh/ssh_host_ed25519_key; "
                        "echo __K705_FP__")
            serial.expect(FINGERPRINT_PROMPT, 30, "fingerprint")
            result["fingerprint"] = last_fingerprint(serial.text)
            serial.send("/usr/bin/svcctl status sshd; /usr/bin/svcctl status ssh-hostkeys; "
                        "echo __K705_STATUS__")
            serial.expect(STATUS_PROMPT, 30, "status")
            result["sshd"] = last_status(serial.text, "sshd")
            result["ssh-hostkeys"] = last_status(serial.text, "ssh-hostkeys")
            serial.send("/usr/bin/cat /tmp/sshd.log; echo __K705_LOG__")
            serial.expect(r"(?m)^__K705_LOG__$", 30, "sshd-log")
            result["sshd_log_tail"] = "\n".join(serial.text.splitlines()[-12:])

        serial.send("/usr/bin/poweroff")
        serial.expect(r"(?m)^power: poweroff$", 120, "shutdown")
        result["qemu_exit"] = process.wait(timeout=60)
    except Exception as error:  # noqa: BLE001 - the probe records every outcome
        result["error"] = repr(error)
        # The pre-fix one-shot waits on its overwrite prompt, so the console can
        # still hold its input reader. Release it, then shut the guest down so
        # the failing run still leaves a complete artifact set.
        try:
            for _ in range(3):
                serial.send("")
                serial.send("echo __K705_SYNC__")
                serial.expect(r"(?m)^__K705_SYNC__$", 15, "sync")
                break
            serial.send("/usr/bin/poweroff")
            serial.expect(r"(?m)^power: poweroff$", 60, "shutdown")
            result["qemu_exit"] = process.wait(timeout=60)
        except Exception as cleanup:  # noqa: BLE001
            result["cleanup_error"] = repr(cleanup)
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    pass
        serial._drain()
        with open(serial_path, "wb") as handle:
            handle.write(bytes(serial.raw))
        if os.path.exists(vars_path):
            os.remove(vars_path)
    print(f"k705: boot={tag} result={json.dumps(result, sort_keys=True)}", flush=True)
    return result


def verdict(first, second):
    """Return the list of contract violations across both boots."""
    problems = []
    for result in (first, second):
        tag = result["boot"]
        if result["error"] is not None:
            problems.append(f"{tag}: {result['error']}")
            continue
        if result.get("cleanup_error") is not None:
            problems.append(f"{tag}: {result['cleanup_error']}")
        if result["qemu_exit"] != 0:
            problems.append(f"{tag}: QEMU exit {result['qemu_exit']}")
        if result["ssh"]["exit"] != 0 or SSH_MARKER not in result["ssh"]["output"]:
            problems.append(f"{tag}: no accepted host SSH login")
        if result["ssh-hostkeys"] != "stopped":
            problems.append(f"{tag}: ssh-hostkeys is {result['ssh-hostkeys']}, not stopped")
        if result["sshd"] != "running":
            problems.append(f"{tag}: sshd is {result['sshd']}, not running")
        if not result["fingerprint"]:
            problems.append(f"{tag}: no host-key fingerprint")
    if first["fingerprint"] and second["fingerprint"]:
        if first["fingerprint"] != second["fingerprint"]:
            problems.append("host key changed between boot 1 and boot 2")
    return problems


def parse_args(argv):
    parser = argparse.ArgumentParser(prog="ssh-hostkeys-reboot-probe")
    parser.add_argument("--root", required=True, help="product checkout root")
    parser.add_argument("--esp", required=True)
    parser.add_argument("--disk", required=True, help="writable UFS root, booted twice")
    parser.add_argument("--out", required=True, help="artifact directory")
    parser.add_argument("--arch", default="x86_64")
    parser.add_argument("--accel", default="kvm", choices=("kvm", "tcg"))
    parser.add_argument("--smp", type=int, default=2)
    parser.add_argument("--boot-timeout", type=int, default=300)
    parser.add_argument("--ssh-timeout", type=int, default=60)
    return parser.parse_args(argv)


def main(argv):
    args = parse_args(argv)
    gate = load_gate(args.root)
    os.makedirs(args.out, exist_ok=True)
    first = run_boot(gate, args, "boot1", args.disk)
    second = run_boot(gate, args, "boot2", args.disk)
    problems = verdict(first, second)
    summary = {"result": "fail" if problems else "pass",
               "problems": problems, "boots": [first, second]}
    summary_path = os.path.join(args.out, "reboot-check.json")
    with open(summary_path, "w", encoding="utf-8") as handle:
        json.dump(summary, handle, indent=2, sort_keys=True)
        handle.write("\n")
    for problem in problems:
        print(f"k705: FAIL {problem}", flush=True)
    if problems:
        print(f"k705: result=fail manifest {summary_path}", flush=True)
        return 1
    print(f"k705: result=pass boot1={first['boot_to_login_ms']}ms "
          f"boot2={second['boot_to_login_ms']}ms ssh=accepted key=unchanged")
    print(f"k705: manifest {summary_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
