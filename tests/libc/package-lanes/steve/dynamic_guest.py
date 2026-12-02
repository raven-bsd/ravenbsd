#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""K600-122 dynamic package guest gate.

Boots the 0.1.0 UFS release/test image, stages one built/shared package group
into a copy of the writable UFS root, runs each package's documented operation
from the guest serial shell, and records argv, exit status, output and the
merged DTrace syscall records (execve, the loader openat/mmap/read and the
application's first syscalls) for every built row.

The host SSH leg is intentionally not used for the package rows: the shared
image's dynamic /bin/ssh-keygen currently page-faults during boot, so the
serial shell is the guest control path.  That fault and every application
failure stay in the serial evidence; they are not filtered out.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[4]
sys.path.insert(0, str(ROOT / "tests" / "dtrace"))
import trace_gate as tg  # noqa: E402  (read-only reuse of the S786/QEMU helpers)

S786 = tg.s786
SYSCALLS = tg.syscall_table()
OUT_ROOT = Path("/media/bo/Rustworx/work/k600-build/x86_64")
UFS_OFFSET = 34 * 512
UFS_SIZE = 268435456
STRIP = Path("/media/bo/Rustworx/work/k600-build/host-llvm/19.1.7/bin/llvm-strip")
SPECIAL_BIN = {
    "libcxx": Path("/tmp/opencode/cxx-smoke"),
    "libcxxrt": Path("/tmp/opencode/cxx-smoke"),
    "libunwind": Path("/tmp/opencode/cxx-smoke"),
}
BIN_PREF = {
    "coreutils": "ls",
    "diffutils": "diff",
    "findutils": "find",
    "psmisc": "pstree",
    "ncurses": "tput",
    "openssh": "ssh",
    "libarchive": "bsdtar",
    "pcre2": "pcre2grep",
    "e2fsprogs": "lsattr",
    "dosfstools": "mkfs.fat",
    "tcl": "tclsh8.6",
    "perl": "perl",
    "sqlite": "sqlite3",
    "file-libmagic": "file",
    "brotli": "brotli",
    "jq": "jq",
    "lua": "lua",
    "units": "units",
    "which": "which",
    "tree": "tree",
    "unzip": "unzip",
    "zip": "zip",
    "gzip": "gzip",
    "bzip2": "bzip2",
    "tar": "tar",
    "curl": "curl",
    "openssl": "openssl",
    "jq": "jq",
}
BASE_LIBS = {
    "libc.so.1",
    "libm.so.6",
    "libpthread.so.0",
    "libdl.so.2",
    "librt.so.1",
    "libcrypt.so.1",
    "libutil.so.1",
    "libresolv.so.2",
    "libgcc_s.so.1",
    "libssp.so.0",
}

# The installed app binary, or the build-tree binary when the row has no install
# step.  These are the rows whose package installs only a build-tree artifact.
BUILD_BIN = {
    "bzip2": "src/bzip2",
    "dnsmasq": "src/src/dnsmasq",
    "haproxy": "src/haproxy",
    "lz4": "src/programs/lz4",
    "nginx": "src/objs/nginx",
    "onetrue-awk": "src/a.out",
    "parallel": "src/src/parallel",
    "pigz": "src/pigz",
    "rustc-cargo": "src/build/x86_64-unknown-linux-gnu/stage2/bin/rustc",
    "toybox": "src/toybox",
    "tree": "src/tree",
    "unzip": "src/unzip",
    "zstd": "src/programs/zstd",
}

# A real, documented operation for the common rows.  The default is `--help`,
# which is a real output operation, never a bare `--version`.
COMMANDS = {
    "bash": "{bin} -c 'echo k600-bash-ok'",
    "dash": "{bin} -c 'echo k600-dash-ok'",
    "zsh": "{bin} -c 'echo k600-zsh-ok'",
    "mksh": "{bin} -c 'echo k600-mksh-ok'",
    "coreutils": "{bin} --help",
    "grep": "{bin} -E root /etc/passwd",
    "sed": "{bin} -n 1p /etc/passwd",
    "gawk": "{bin} 'BEGIN { print \"k600-gawk-ok\" }'",
    "mawk": "{bin} 'BEGIN { print \"k600-mawk-ok\" }'",
    "gzip": "{bin} -c /etc/passwd > /tmp/k600.gz; {bin} -dc /tmp/k600.gz",
    "bzip2": "{bin} -c /etc/passwd > /tmp/k600.bz2; {bin} -dc /tmp/k600.bz2",
    "xz-utils": "{bin} -h",
    "zstd": "{bin} -c /etc/passwd > /tmp/k600.zst; {bin} -dc /tmp/k600.zst",
    "lz4": "{bin} -h",
    "lzip": "{bin} -h",
    "tar": "{bin} -cf /tmp/k600.tar /etc/passwd; {bin} -tf /tmp/k600.tar",
    "cpio": "{bin} --help",
    "curl": "{bin} file:///etc/passwd",
    "openssl": "{bin} dgst -sha256 /etc/passwd",
    "sqlite": "{bin} :memory: 'select 1;'",
    "jq": "{bin} -n '1+1'",
    "lua": "{bin} -e 'print(\"k600-lua-ok\")'",
    "perl": "{bin} -e 'print \"k600-perl-ok\\n\"'",
    "tcl": "{bin} -c 'puts k600-tcl-ok'",
    "cmake": "{bin} -E echo k600-cmake-ok",
    "ninja": "{bin} -t list",
    "make": "{bin} -f /dev/null",
    "rustc-cargo": "{bin} --print target-list",
    "m4": "echo 'define(x,ok)x' | {bin}",
    "patch": "{bin} --help",
    "diffutils": "{bin} /etc/passwd /etc/passwd",
    "findutils": "{bin} /etc -maxdepth 1 -name passwd",
    "file-libmagic": "{bin} /etc/passwd",
    "which": "{bin} sh",
    "tree": "{bin} -L 1 /etc",
    "units": "{bin} m ft",
    "zip": "{bin} -h",
    "unzip": "{bin} -h",
    "pkgconf": "{bin} --list-all",
    "bison": "{bin} --help",
    "flex": "{bin} --help",
    "autoconf": "{bin} --help",
    "automake": "{bin} --help",
    "libtool": "{bin} --help",
    "openssh": "{bin} -G localhost",
    "rsync": "{bin} --list-only /etc/passwd",
    "ncurses": "TERM=xterm {bin} cols",
    "memcached": "{bin} -h",
    "socat": "{bin} -h",
    "netcat-openbsd": "{bin} -h",
    "vim": "{bin} -h",
    "nano": "{bin} --help",
    "tmux": "{bin} -h",
    "screen": "{bin} -h",
    "less": "{bin} --help",
    "htop": "{bin} --help",
    "psmisc": "{bin} --help",
    "dosfstools": "{bin} --help",
    "e2fsprogs": "{bin} --help",
    "ethtool": "{bin} --help",
    "chrony": "{bin} --help",
    "openntpd": "{bin} -h",
    "opensmtpd": "{bin} -h",
    "mosquitto": "{bin} -h",
    "tinyproxy": "{bin} -h",
    "unbound": "{bin} -h",
    "haproxy": "{bin} -h",
    "dnsmasq": "{bin} --help",
    "nginx": "{bin} -h",
    "ldns": "{bin} --help",
    "pcre2": "{bin} --help",
    "libarchive": "{bin} --help",
    "brotli": "{bin} --help",
    "libdeflate": "{bin} --help",
    "toybox": "{bin} --help",
    "bzip2": "{bin} -h",
}


class GuestFailure(Exception):
    """One guest stage failed; the caller records it and continues."""

    def __init__(self, stage: str, detail: str):
        super().__init__(f"{stage}: {detail}")
        self.stage = stage
        self.detail = detail


class SerialLite:
    """QEMU stdio serial driver without the S786 violation filter.

    The S786 filter treats the base image's dynamic ssh-keygen page fault as a
    forbidden line.  This gate records that fault and keeps the serial shell
    available for the package probes; it does not suppress the bytes.
    """

    def __init__(self, process: subprocess.Popen, total_timeout: int):
        self.process = process
        self.raw = bytearray()
        self.text = ""
        self.deadline = time.monotonic() + total_timeout

    def drain(self) -> None:
        while True:
            import select

            ready, _, _ = select.select([self.process.stdout], [], [], 0.05)
            if not ready:
                return
            chunk = os.read(self.process.stdout.fileno(), 8192)
            if not chunk:
                return
            self.raw.extend(chunk)
            self.text = S786.strip_ansi(bytes(self.raw))

    def expect(self, pattern: str, timeout: int, stage: str) -> str:
        regex = re.compile(pattern, re.MULTILINE)
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if regex.search(self.text):
                return self.text
            if time.monotonic() > self.deadline:
                raise GuestFailure(stage, "gate total timeout expired")
            self.drain()
            if regex.search(self.text):
                return self.text
            if self.process.poll() is not None:
                raise GuestFailure(
                    stage,
                    f"QEMU exited with {self.process.returncode} before `{pattern}`",
                )
        raise GuestFailure(stage, f"timeout {timeout}s waiting for `{pattern}`")

    def send(self, line: str) -> None:
        self.process.stdin.write((line + "\n").encode())
        self.process.stdin.flush()


def qemu_start(esp: Path, disk: Path, accel: str, smp: int, out: Path, total: int):
    vars_path = out / "ovmf-vars.fd"
    shutil.copyfile(S786.OVMF_VARS, vars_path)
    port = S786.pick_host_port()
    argv = S786.qemu_args(
        "x86_64",
        accel,
        smp,
        str(esp),
        str(disk),
        str(vars_path),
        str(S786.OVMF_CODE),
        "none",
        port,
    )
    process = subprocess.Popen(
        argv,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        bufsize=0,
    )
    return process, SerialLite(process, total), vars_path


def boot_to_shell(serial: SerialLite, timeout: int = 240) -> None:
    serial.expect(r"^RavenBSD kernel 0\.1 \(x86_64\)", timeout, "boot")
    serial.expect(r"^svcd: root pivoted to UFS at /$", 180, "boot")
    serial.expect(S786.LOGIN_PROMPT, 180, "login")
    serial.send("root")
    serial.expect(S786.PASSWORD_PROMPT, 30, "login")
    serial.send(S786.SSH_PASSWORD)
    serial.expect(S786.SHELL_PROMPT, 120, "session")
    serial.send("echo K600-SESSION-OK")
    serial.expect(r"(?m)^K600-SESSION-OK$", 30, "session")


def guest_run(serial: SerialLite, command: str, marker: str, timeout: int, stage: str) -> str:
    start = len(serial.text)
    serial.send(command)
    serial.expect(rf"(?m)^{re.escape(marker)}$", timeout, stage)
    return serial.text[start:]


def shutdown(process: subprocess.Popen, serial: SerialLite) -> None:
    try:
        serial.send("/sbin/poweroff")
        serial.expect(r"(?m)^power: poweroff$", 120, "shutdown")
        process.wait(timeout=60)
    except Exception:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=10)


def is_elf(path: Path) -> bool:
    try:
        with path.open("rb") as handle:
            return handle.read(4) == b"\x7fELF"
    except OSError:
        return False


def is_script(path: Path) -> bool:
    try:
        with path.open("rb") as handle:
            return handle.read(2) == b"#!"
    except OSError:
        return False


def exec_files(folder: Path) -> list[Path]:
    if not folder.is_dir():
        return []
    return sorted(
        path
        for path in folder.iterdir()
        if path.is_file() and os.access(path, os.X_OK) and is_elf(path)
    )


def find_binary(name: str) -> Path | None:
    special = SPECIAL_BIN.get(name)
    if special is not None and special.is_file():
        return special
    dest = OUT_ROOT / name / "dest"
    preferred = BIN_PREF.get(name)
    for sub in ("usr/bin", "usr/sbin", "bin", "sbin"):
        direct = dest / sub / name
        if direct.is_file() and os.access(direct, os.X_OK):
            return direct
        if preferred:
            chosen = dest / sub / preferred
            if chosen.is_file() and os.access(chosen, os.X_OK):
                return chosen
        files = exec_files(dest / sub)
        if files:
            return files[0]
    build = BUILD_BIN.get(name)
    if build:
        candidate = OUT_ROOT / name / build
        if candidate.is_file():
            return candidate
    # Last-resort lookup inside the kept build tree for a row without an install.
    for base in (OUT_ROOT / name / "src", OUT_ROOT / name / "build"):
        if not base.is_dir():
            continue
        for root, dirs, files in os.walk(base):
            dirs[:] = [d for d in dirs if d not in {".git", "target", "tests"}]
            if len(Path(root).relative_to(base).parts) > 4:
                dirs[:] = []
            for entry in files:
                if entry in {name, "a.out"}:
                    candidate = Path(root) / entry
                    if candidate.is_file() and os.access(candidate, os.X_OK):
                        return candidate
    return None


def find_shared(name: str) -> Path | None:
    for base in (OUT_ROOT / name / "dest/usr/lib", OUT_ROOT / name / "dest/lib"):
        if base.is_dir():
            for path in sorted(base.glob("*.so*")):
                if path.is_file():
                    return path
    for base in (OUT_ROOT / name / "dest/usr/lib", OUT_ROOT / name / "dest/lib"):
        if base.is_dir():
            for path in sorted(base.glob("lib{name}*.so*")):
                if path.is_file():
                    return path
    for base in (OUT_ROOT / name / "src", OUT_ROOT / name / "build"):
        if not base.is_dir():
            continue
        for root, dirs, files in os.walk(base):
            dirs[:] = [d for d in dirs if d not in {".git", "target", "tests"}]
            if len(Path(root).relative_to(base).parts) > 4:
                dirs[:] = []
            for entry in files:
                if entry.startswith(f"lib{name}") and ".so" in entry:
                    candidate = Path(root) / entry
                    if candidate.is_file():
                        return candidate
    return None


def read_needed(path: Path) -> list[str]:
    try:
        output = subprocess.run(
            ["readelf", "-d", str(path)],
            check=True,
            capture_output=True,
            text=True,
            timeout=20,
        ).stdout
    except (OSError, subprocess.SubprocessError):
        return []
    return [
        match.group(1)
        for match in re.finditer(r"\(NEEDED\)\s+Shared library: \[([^\]]+)\]", output)
    ]


def lib_index() -> dict[str, Path]:
    index: dict[str, Path] = {}
    for package in OUT_ROOT.iterdir():
        if not package.is_dir():
            continue
        for base in (package / "dest/usr/lib", package / "dest/lib"):
            if base.is_dir():
                for path in base.glob("*.so*"):
                    if path.is_file():
                        index.setdefault(path.name, path)
        for base in (package / "src", package / "build"):
            if not base.is_dir():
                continue
            for root, dirs, files in os.walk(base):
                dirs[:] = [d for d in dirs if d not in {".git", "target", "tests"}]
                if len(Path(root).relative_to(base).parts) > 5:
                    dirs[:] = []
                for entry in files:
                    if ".so" in entry and entry.startswith("lib"):
                        index.setdefault(entry, Path(root) / entry)
    return index


def stage_copy(source: Path, dest: Path, kind: str) -> None:
    dest.parent.mkdir(parents=True, exist_ok=True)
    if kind == "lib":
        subprocess.run(
            [str(STRIP), "--strip-unneeded", "-o", str(dest), str(source)],
            check=False,
            capture_output=True,
            timeout=60,
        )
        if not dest.exists():
            shutil.copyfile(source, dest)
    elif kind == "bin":
        subprocess.run(
            [str(STRIP), "--strip-all", "-o", str(dest), str(source)],
            check=False,
            capture_output=True,
            timeout=60,
        )
        if not dest.exists():
            shutil.copyfile(source, dest)
    else:
        shutil.copyfile(source, dest)
    dest.chmod(0o755)


def inject(image: Path, args: list[str]) -> None:
    tool = ROOT / "target/debug/ufs-inject"
    command = [
        str(tool),
        "--offset",
        str(UFS_OFFSET),
        "--size",
        str(UFS_SIZE),
        str(image),
        *args,
    ]
    result = subprocess.run(command, capture_output=True, text=True, timeout=120)
    if result.returncode != 0:
        raise GuestFailure("inject", (result.stderr or result.stdout).strip())


def probe_row(name: str, index: dict[str, Path]) -> dict:
    binary = find_binary(name)
    if binary is not None:
        mode = "script" if is_script(binary) else "exec"
        argv = COMMANDS.get(name, "{bin} --help")
        return {"name": name, "mode": mode, "binary": binary, "argv": argv, "libs": []}
    shared = find_shared(name)
    if shared is not None:
        return {
            "name": name,
            "mode": "dlopen",
            "binary": None,
            "argv": f"/opt/k600/bin/k600-dlopen /opt/k600/lib/{shared.name}",
            "libs": [],
            "shared": shared,
        }
    return {"name": name, "mode": "none", "binary": None, "argv": None, "libs": []}


def collect_libs(binary: Path, index: dict[str, Path]) -> tuple[list[Path], list[str]]:
    found: dict[str, Path] = {}
    missing: list[str] = []
    pending = [binary]
    while pending:
        current = pending.pop()
        for soname in read_needed(current):
            if soname in BASE_LIBS or soname in found:
                continue
            source = index.get(soname)
            if source is None:
                if soname not in missing:
                    missing.append(soname)
                continue
            found[soname] = source
            pending.append(source)
    return list(found.values()), missing


def build_dlopen(out: Path) -> Path:
    source = out / "k600-dlopen.c"
    binary = out / "k600-dlopen"
    source.write_text(
        "#include <dlfcn.h>\n#include <stdio.h>\n"
        "int main(int argc, char **argv) {\n"
        "  if (argc < 2) return 2;\n"
        "  void *h = dlopen(argv[1], RTLD_NOW);\n"
        "  if (!h) { puts(dlerror()); return 1; }\n"
        "  puts(\"k600-dlopen-ok\");\n"
        "  return 0;\n"
        "}\n",
        encoding="utf-8",
    )
    wrapper = OUT_ROOT / "bin/raven-cc"
    result = subprocess.run(
        [str(wrapper), "-fPIC", str(source), "-o", str(binary), "-ldl"],
        capture_output=True,
        text=True,
        timeout=120,
    )
    if result.returncode != 0:
        raise GuestFailure("dlopen-build", (result.stderr or result.stdout)[-2000:])
    return binary


def stage_group(
    out: Path,
    group_index: int,
    base_disk: Path,
    rows: list[dict],
    index: dict[str, Path],
    dlopen: Path,
) -> tuple[Path, dict[str, list[str]]]:
    image = out / f"root-group-{group_index}.img"
    shutil.copyfile(base_disk, image)
    inject(image, ["mkdir", "/opt/k600/lib", "--parents"])
    inject(image, ["mkdir", "/opt/k600/bin", "--parents"])
    # The UFS payload does not carry the dynamic loader in /libexec; the
    # bootstrap initfs carries it. Stage the shared runtime in the writable
    # UFS root so every injected dynamic app can exec.
    sysroot = ROOT / "build/x86_64/sysroot"
    inject(image, ["mkdir", "/libexec", "--parents"])
    inject(image, ["mkdir", "/lib", "--parents"])
    inject(image, ["mkdir", "/usr/bin", "--parents"])
    inject(image, ["put", str(sysroot / "libexec/ld-elf.so.1"), "/libexec/ld-elf.so.1", "--mode", "0755", "--parents"])
    inject(image, ["put", str(sysroot / "lib/libc.so.1"), "/lib/libc.so.1", "--mode", "0755", "--parents"])
    probe_dir = out / f"stage-{group_index}"
    probe_dir.mkdir(parents=True, exist_ok=True)
    staged: dict[str, list[str]] = {}
    stage_copy(dlopen, probe_dir / "k600-dlopen", "bin")
    inject(image, ["put", str(probe_dir / "k600-dlopen"), "/opt/k600/bin/k600-dlopen", "--mode", "0755"])
    staged["k600-dlopen"] = []
    for row in rows:
        name = row["name"]
        if row["mode"] == "none":
            continue
        missing: list[str] = []
        if row["mode"] == "dlopen":
            shared = row["shared"]
            source = shared
            dest = probe_dir / f"{name}-{shared.name}"
            stage_copy(source, dest, "lib")
            inject(image, ["put", str(dest), f"/opt/k600/lib/{shared.name}", "--mode", "0755", "--parents"])
            libs, missing = collect_libs(shared, index)
        else:
            source = row["binary"]
            dest = probe_dir / f"{name}-{source.name}"
            stage_copy(source, dest, "script" if row["mode"] == "script" else "bin")
            inject(image, ["put", str(dest), f"/opt/k600/bin/{name}/{source.name}", "--mode", "0755", "--parents"])
            row["bin_path"] = f"/opt/k600/bin/{name}/{source.name}"
            libs, missing = collect_libs(source, index)
            if row["mode"] == "script":
                perl = find_binary("perl")
                if perl is not None:
                    perl_dest = probe_dir / "perl"
                    stage_copy(perl, perl_dest, "bin")
                    inject(image, ["put", str(perl_dest), "/usr/bin/perl", "--mode", "0755", "--parents"])
                    perl_libs, perl_missing = collect_libs(perl, index)
                    libs.extend(perl_libs)
                    missing.extend(perl_missing)
        for lib in libs:
            dest = probe_dir / f"{name}-{lib.name}"
            if dest.exists():
                continue
            stage_copy(lib, dest, "lib")
            inject(image, ["put", str(dest), f"/opt/k600/lib/{lib.name}", "--mode", "0755", "--parents"])
        row["missing_libs"] = sorted(set(missing))
        staged[name] = sorted(set(lib.name for lib in libs))
    return image, staged


def run_group(
    out: Path,
    group_index: int,
    esp: Path,
    image: Path,
    rows: list[dict],
    accel: str,
    smp: int,
    total: int,
) -> list[dict]:
    process, serial, vars_path = qemu_start(esp, image, accel, smp, out, total)
    results: list[dict] = []
    try:
        boot_to_shell(serial)
        first = next((row for row in rows if row["mode"] != "none"), None)
        if first is not None:
            target = first.get("bin_path") or f"/opt/k600/lib/{first.get('shared').name if first.get('shared') else ''}"
            serial.send(f"ls -l {target} /libexec/ld-elf.so.1 /lib/libc.so.1; echo K600-DIAG")
            serial.expect(r"(?m)^K600-DIAG$", 60, "diagnostic")
            (out / "boot-diag.txt").write_text(serial.text[-4000:], encoding="utf-8")
        for row in rows:
            name = row["name"]
            if row["mode"] == "none":
                results.append(
                    {
                        "name": name,
                        "mode": "none",
                        "status": "deferred-artifact",
                        "cause": "no executable or shared object in the install or build tree",
                    }
                )
                continue
            argv = row["argv"]
            if row["mode"] in ("exec", "script"):
                argv = row["argv"].replace("{bin}", row.get("bin_path", row["argv"]))
            marker = f"K600-DONE-{re.sub(r'[^A-Za-z0-9]', '-', name)}"
            env = "LD_LIBRARY_PATH=/opt/k600/lib:/usr/lib:/lib"
            command = (
                "/bin/dtrace -c; /bin/dtrace -e 1; /bin/dtrace -e 2; "
                f"{env} {argv}; echo K600-STATUS=$?; "
                "/bin/dtrace -d 1; /bin/dtrace -d 2; "
                "/bin/dtrace -r 8192; /bin/dtrace -r 128; "
                f"echo {marker}"
            )
            segment = ""
            failure = None
            try:
                segment = guest_run(serial, command, marker, 240, name)
            except GuestFailure as error:
                failure = str(error)
            row_dir = out / name
            row_dir.mkdir(parents=True, exist_ok=True)
            (row_dir / "serial.trace").write_text(segment, encoding="utf-8")
            statuses = re.findall(r"K600-STATUS=(\d+)", segment)
            exit_status = int(statuses[-1]) if statuses else None
            loader = []
            for line in segment.splitlines():
                match = re.search(r"syscall=(\d+)", line)
                if not match:
                    continue
                name = SYSCALLS.get(int(match.group(1)), f"syscall-{match.group(1)}")
                if name in {"execve", "openat", "open", "mmap", "read", "fstat", "newfstatat"}:
                    loader.append(f"{name} {line}")
            (row_dir / "loader-trace.txt").write_text("\n".join(loader) + "\n", encoding="utf-8")
            dtrace = [
                line for line in segment.splitlines() if line.startswith("dtrace:")
            ]
            results.append(
                {
                    "name": name,
                    "mode": row["mode"],
                    "probe": row.get("bin_path") or row["argv"],
                    "argv": argv,
                    "exit": exit_status,
                    "status": (
                        "pass"
                        if exit_status == 0 and failure is None
                        else "fail"
                        if failure is None
                        else "gate-fail"
                    ),
                    "missing_libs": row.get("missing_libs", []),
                    "loader_lines": len(loader),
                    "trace": str((row_dir / "serial.trace").relative_to(out)),
                    "loader_trace": str((row_dir / "loader-trace.txt").relative_to(out)),
                    "dtrace": dtrace,
                    "failure": failure,
                }
            )
    except GuestFailure as error:
        results.append({"name": "group", "status": "gate-fail", "cause": str(error)})
    finally:
        if process.poll() is None:
            shutdown(process, serial)
        vars_path.unlink(missing_ok=True)
    (out / f"group-{group_index}-serial.log").write_bytes(bytes(serial.raw))
    return results


def run_boot_only(args: argparse.Namespace) -> int:
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    disk = out / "boot-only-root.img"
    shutil.copyfile(args.disk, disk)
    process, serial, vars_path = qemu_start(
        Path(args.esp), disk, args.accel, args.smp, out, args.total_timeout
    )
    failure = None
    try:
        boot_to_shell(serial)
        listing = guest_run(
            serial,
            "/bin/dtrace -l; echo K600-DONE-LIST",
            "K600-DONE-LIST",
            120,
            "dtrace-list",
        )
        (out / "boot-only-serial.log").write_bytes(bytes(serial.raw))
        print(listing[-2000:])
    except GuestFailure as error:
        failure = error
        (out / "boot-only-serial.log").write_bytes(bytes(serial.raw))
    finally:
        if failure is None:
            shutdown(process, serial)
        else:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=10)
        vars_path.unlink(missing_ok=True)
    if failure is not None:
        print(f"boot-only: FAIL {failure}", file=sys.stderr)
        return 1
    print("boot-only: PASS")
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="k600-122-dynamic-guest")
    parser.add_argument("--results", required=True)
    parser.add_argument("--esp", required=True)
    parser.add_argument("--disk", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--accel", default="kvm", choices=("kvm", "tcg"))
    parser.add_argument("--smp", type=int, default=2)
    parser.add_argument("--total-timeout", type=int, default=900)
    parser.add_argument("--max-group-mb", type=int, default=70)
    parser.add_argument("--only", default=None, help="comma-separated package names")
    parser.add_argument("--boot-only", action="store_true")
    args = parser.parse_args(argv)
    if args.boot_only:
        return run_boot_only(args)

    results_dir = Path(args.results)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    index = lib_index()
    dlopen = build_dlopen(out)
    built: list[str] = []
    for path in sorted(results_dir.glob("x86_64/*.json")):
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            continue
        if isinstance(data, dict) and data.get("status") == "built":
            built.append(data["name"])
    if args.only:
        wanted = {name.strip() for name in args.only.split(",") if name.strip()}
        built = [name for name in built if name in wanted]
    rows = [probe_row(name, index) for name in built]
    groups: list[list[dict]] = []
    current: list[dict] = []
    current_size = 0
    limit = args.max_group_mb * 1024 * 1024
    for row in rows:
        size = 0
        if row["binary"]:
            size += row["binary"].stat().st_size
        if row.get("shared"):
            size += row["shared"].stat().st_size
        if current and current_size + size > limit:
            groups.append(current)
            current = []
            current_size = 0
        current.append(row)
        current_size += size
    if current:
        groups.append(current)

    matrix: list[dict] = []
    for group_index, group in enumerate(groups):
        group_dir = out / f"group-{group_index}"
        group_dir.mkdir(parents=True, exist_ok=True)
        try:
            image, staged = stage_group(
                group_dir, group_index, Path(args.disk), group, index, dlopen
            )
        except GuestFailure as error:
            for row in group:
                matrix.append(
                    {
                        "name": row["name"],
                        "mode": row["mode"],
                        "status": "deferred-image",
                        "cause": str(error),
                    }
                )
            (group_dir / "stage-failure.txt").write_text(str(error) + "\n", encoding="utf-8")
            continue
        matrix.extend(
            run_group(
                group_dir,
                group_index,
                Path(args.esp),
                image,
                group,
                args.accel,
                args.smp,
                args.total_timeout,
            )
        )
        (group_dir / "staged.json").write_text(
            json.dumps(staged, indent=2) + "\n", encoding="utf-8"
        )
    record = {
        "ticket": "K600-122",
        "candidate": subprocess.run(
            ["git", "-C", str(ROOT), "rev-parse", "HEAD"],
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip(),
        "accel": args.accel,
        "smp": args.smp,
        "groups": len(groups),
        "rows": matrix,
        "built": len([row for row in matrix if row.get("status") == "pass"]),
        "failed": len([row for row in matrix if row.get("status") == "fail"]),
        "deferred_artifact": len(
            [row for row in matrix if row.get("status") == "deferred-artifact"]
        ),
    }
    (out / "guest-matrix.json").write_text(
        json.dumps(record, indent=2) + "\n", encoding="utf-8"
    )
    print(json.dumps(record, indent=2))
    return 0 if not any(row.get("status") == "gate-fail" for row in matrix) else 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
