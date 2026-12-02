#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Guest package smoke runner.

Boots the 0.1.0-ufs release image through the S786 gate builder, logs in on the
serial console, and uses the host-to-guest SSH command channel to stage one
built libc-world package at a time under `/opt/k600/<name>/` and run that
package's suite tests. A package is carried into the guest as a tar payload
streamed over SSH stdin and extracted with a bootstrap `/opt/k600/_tools/tar`
copied once from the built `tar` package, so modes and symlinks survive and no
per-file round trip is needed.

The runner checkpoints results after every package, so a fresh boot after a
guest panic, hang or forced kill resumes with the completed rows preserved.
`--installed` runs the same manifests against files already installed in the
image instead of staging a build tree row.

Exit status is 0 only when every selected test passed.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path

try:  # Python 3.11+
    import tomllib as toml_module
except ModuleNotFoundError:  # Python 3.10: tomli is the same parser, frozen upstream
    import tomli as toml_module

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent.parent
GATE_MODULE = REPO_ROOT / "tests" / "boot" / "0.1.0-ufs-gate" / "gate.py"
SUITES = HERE / "suites"
SCRIPTS = HERE / "scripts"

DEFAULT_TEST_TIMEOUT = 30
TAIL_LIMIT = 2048
SUITE_DIR = "_suite"
GUEST_SHELL = "/bin/brush"
BASE = "/opt/k600"
TOOLS_DIR = BASE + "/_tools"
BOOTSTRAP_TAR = TOOLS_DIR + "/tar"
SSH_SLACK_SECONDS = 45
DEFAULT_BUILD_TREE = "/media/bo/Rustworx/work/k600-build/x86_64"
DEFAULT_IMAGE = REPO_ROOT / "build" / "x86_64" / "0.1.0-ufs-root.img"
DEFAULT_ESP = REPO_ROOT / "build" / "s786" / "x86_64" / "0.1.0-ufs-esp.img"
SSH_USER = os.environ.get("RAVEN_SSH_USER", "root")
SSH_PASSWORD = "raven"
SUITE_STATUSES = ("runnable", "not-runnable", "absent")
PACKAGE_KEYS = {"name", "files", "suite", "test"}
TEST_KEYS = {"name", "argv", "script", "stdin", "expect_exit", "expect_stdout", "timeout"}
SUITE_KEYS = {"command", "status", "reason"}
HOST_PATHS = ("/usr/bin/ssh", "/bin/ssh")

ASKPASS_SCRIPT = '#!/bin/sh\nprintf "%s\\n" "$K600_SSH_PASSWORD"\n'


class ManifestError(Exception):
    """A suite manifest entry is malformed or names something that does not exist."""

    def __init__(self, message, package=None, path=None):
        super().__init__(message)
        self.package = package
        self.path = path


@dataclass(frozen=True)
class TestSpec:
    """One functional test of one package."""

    name: str
    argv: tuple[str, ...] | None
    script: str | None
    stdin: str | None
    expect_exit: int | None
    expect_stdout: str | None
    timeout: int


@dataclass(frozen=True)
class SuiteRow:
    """One row of the package's upstream test-suite inventory."""

    command: str
    status: str
    reason: str


@dataclass(frozen=True)
class PackageSpec:
    """One pool package and the tests the suite runs on it."""

    name: str
    files: tuple[str, ...] | None
    suite: tuple[SuiteRow, ...]
    tests: tuple[TestSpec, ...]


def _expect_table(value, package, what):
    if not isinstance(value, dict):
        raise ManifestError(f"{package}: `{what}` must be a table", package)
    return value


def _expect_string(value, package, what):
    if not isinstance(value, str) or not value:
        raise ManifestError(f"{package}: `{what}` must be a non-empty string", package)
    return value


def _reject_unknown(table, allowed, package, what):
    unknown = sorted(set(table) - allowed)
    if unknown:
        raise ManifestError(
            f"{package}: unknown {what} field(s) {', '.join(unknown)}", package
        )


def _parse_test(raw, package):
    table = _expect_table(raw, package, "test")
    _reject_unknown(table, TEST_KEYS, package, "test")
    name = _expect_string(table.get("name"), package, "test name")
    argv = table.get("argv")
    script = table.get("script")
    if (argv is None) == (script is None):
        raise ManifestError(
            f"{package}/{name}: exactly one of `argv` or `script` is required", package
        )
    if argv is not None:
        if not isinstance(argv, list) or not argv:
            raise ManifestError(f"{package}/{name}: `argv` must be a non-empty array", package)
        for word in argv:
            if not isinstance(word, str) or not word:
                raise ManifestError(f"{package}/{name}: `argv` entries must be strings", package)
        argv = tuple(argv)
    else:
        script = _expect_string(script, package, "script")
        normalize_member(script, package)
        script = Path(script).as_posix()
    stdin = table.get("stdin")
    if stdin is not None and not isinstance(stdin, str):
        raise ManifestError(f"{package}/{name}: `stdin` must be a string", package)
    expect_exit = table.get("expect_exit")
    if expect_exit is not None and not isinstance(expect_exit, int):
        raise ManifestError(f"{package}/{name}: `expect_exit` must be an integer", package)
    expect_stdout = table.get("expect_stdout")
    if expect_stdout is not None and not isinstance(expect_stdout, str):
        raise ManifestError(f"{package}/{name}: `expect_stdout` must be a string", package)
    timeout = table.get("timeout", DEFAULT_TEST_TIMEOUT)
    if not isinstance(timeout, int) or isinstance(timeout, bool) or timeout < 1:
        raise ManifestError(f"{package}/{name}: `timeout` must be a positive integer", package)
    return TestSpec(name, argv, script, stdin, expect_exit, expect_stdout, timeout)


def _parse_suite_row(raw, package):
    table = _expect_table(raw, package, "suite")
    _reject_unknown(table, SUITE_KEYS, package, "suite")
    command = _expect_string(table.get("command"), package, "suite command")
    status = _expect_string(table.get("status"), package, "suite status")
    if status not in SUITE_STATUSES:
        raise ManifestError(f"{package}: suite status `{status}` is not one of {SUITE_STATUSES}", package)
    reason = _expect_string(table.get("reason"), package, "suite reason")
    return SuiteRow(command, status, reason)


def _parse_package(raw):
    table = _expect_table(raw, "<package>", "package")
    _reject_unknown(table, PACKAGE_KEYS, "<package>", "package")
    name = _expect_string(table.get("name"), "<package>", "name")
    files = table.get("files")
    if files is not None:
        if not isinstance(files, list) or not files:
            raise ManifestError(f"{name}: `files` must be a non-empty array", name)
        for entry in files:
            if not isinstance(entry, str) or not entry:
                raise ManifestError(f"{name}: `files` entries must be strings", name)
        files = tuple(files)
    suite = table.get("suite")
    if suite is None:
        suite = ()
    elif not isinstance(suite, list):
        raise ManifestError(f"{name}: `suite` must be an array of tables", name)
    else:
        suite = tuple(_parse_suite_row(row, name) for row in suite)
    raw_tests = table.get("test")
    if not raw_tests:
        raise ManifestError(f"{name}: at least one `[[package.test]]` is required", name)
    tests = tuple(_parse_test(row, name) for row in raw_tests)
    names = [test.name for test in tests]
    if len(set(names)) != len(names):
        raise ManifestError(f"{name}: duplicate test name", name)
    return PackageSpec(name, files, suite, tests)


def parse_manifest(text, source="suite"):
    """Parse and validate one suite manifest."""
    try:
        document = toml_module.loads(text)
    except Exception as error:  # tomllib raises its own decode subclass
        raise ManifestError(f"{source}: {error}") from error
    if not isinstance(document, dict) or not isinstance(document.get("package"), list):
        raise ManifestError(f"{source}: no `[[package]]` entries")
    packages = []
    seen = set()
    for raw in document["package"]:
        package = _parse_package(raw)
        if package.name in seen:
            raise ManifestError(f"duplicate package `{package.name}`", package.name)
        seen.add(package.name)
        packages.append(package)
    if not packages:
        raise ManifestError(f"{source}: no packages")
    return packages


def load_manifest(path):
    """Read one suite manifest from disk."""
    try:
        text = Path(path).read_text()
    except OSError as error:
        raise ManifestError(f"{path}: {error}", path=str(path)) from error
    return parse_manifest(text, source=str(path))


def normalize_member(name, package=None):
    """Validate one dest-relative path and return it in posix form."""
    if not isinstance(name, str) or not name:
        raise ManifestError("empty member path", package, name)
    if name.startswith("/"):
        raise ManifestError(f"absolute member path `{name}`", package, name)
    parts = [part for part in name.split("/") if part not in ("", ".")]
    if any(part == ".." for part in parts):
        raise ManifestError(f"member path escapes the package root: `{name}`", package, name)
    return "/".join(parts)


def resolve_files(dest_root, package):
    """Return the sorted dest-relative members that make up the package."""
    root = Path(dest_root)
    if package.files is None:
        if not root.is_dir():
            raise ManifestError(f"no dest tree for `{package.name}` at {root}", package.name)
        members = []
        for path in root.rglob("*"):
            relative = path.relative_to(root).as_posix()
            if path.is_symlink() or path.is_file():
                members.append(relative)
        if not members:
            raise ManifestError(f"empty dest tree for `{package.name}` at {root}", package.name)
        return sorted(members)
    resolved = []
    for entry in package.files:
        member = normalize_member(entry, package.name)
        if not os.path.lexists(root / member):
            raise ManifestError(
                f"unknown file `{member}` in package `{package.name}`", package.name, member
            )
        resolved.append(member)
    return sorted(resolved)


def _tar_filter(info):
    info.uid = 0
    info.gid = 0
    info.uname = ""
    info.gname = ""
    return info


def build_payload(dest_root, package, scripts_dir=None):
    """Build the tar payload that carries one package into the guest."""
    members = resolve_files(dest_root, package)
    root = Path(dest_root)
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w") as archive:
        for member in members:
            archive.add(root / member, arcname=member, recursive=False, filter=_tar_filter)
        for test in package.tests:
            if test.script is None:
                continue
            if scripts_dir is None:
                raise ManifestError(
                    f"{package.name}/{test.name}: script `{test.script}` needs a scripts directory",
                    package.name,
                    test.script,
                )
            source = Path(scripts_dir) / test.script
            if not source.is_file():
                raise ManifestError(
                    f"{package.name}/{test.name}: missing script `{test.script}`",
                    package.name,
                    str(source),
                )
            info = archive.gettarinfo(str(source), arcname=f"{SUITE_DIR}/{test.script}")
            info.mode = 0o755
            info = _tar_filter(info)
            with open(source, "rb") as handle:
                archive.addfile(info, handle)
    return buffer.getvalue()


def shquote(value):
    """POSIX single-quote `value` so the guest shell sees it unchanged."""
    return "'" + str(value).replace("'", "'\\''") + "'"


def sh_unquote(quoted):
    """Inverse of [`shquote`], used by the unit checks."""
    if not quoted.startswith("'") or not quoted.endswith("'"):
        raise ValueError("not a single-quoted word")
    return quoted[1:-1].replace("'\\''", "'")


def sink_command(spool):
    """The whole SSH session command that writes stdin to `spool`.

    `exec` replaces the login shell, so the copy runs on the libc `execve` path:
    the child receives the session's readiness event and blocking standard
    descriptors (K600-135). A normally spawned child on this image lacks that
    inherited event and a read above the channel buffer still returns EAGAIN;
    the transfer therefore must not go through the shell's ordinary spawn.
    """
    return f"exec cat > {shquote(spool)}"


def extract_command(tar, spool, package_root):
    """The guest command that extracts `spool` under `package_root`.

    GNU tar on this candidate cannot open its `-C`/`--directory` operand
    (`open(O_DIRECTORY)` returns EINVAL), so the shell changes directory and
    tar extracts there. `-m` keeps the archive round trip from asserting file
    modification times: `utime` currently returns EFAULT in the guest, and
    restoring an mtime is not part of the package test.
    """
    return (
        f"mkdir -p {shquote(package_root)} && cd {shquote(package_root)} && "
        f"{shquote(tar)} -xm --no-same-owner -f {shquote(spool)} && rm -f {shquote(spool)}"
    )


def guest_command(pkg_root, test):
    """Return the remote shell command that runs one test from the package root."""
    prefix = f"cd {shquote(pkg_root)} && PKG_ROOT={shquote(pkg_root)}"
    if test.argv is not None:
        return prefix + " " + " ".join(shquote(word) for word in test.argv)
    return prefix + " " + shquote(GUEST_SHELL) + " " + shquote(f"{pkg_root}/{SUITE_DIR}/{test.script}")


def test_stdin(test):
    """The payload the test's stdin receives, or None."""
    return None if test.stdin is None else test.stdin.encode()


def test_verdict(exit_code, stdout, expect_exit=None, expect_stdout=None):
    """Return `pass` when the exit code and stdout match the manifest."""
    expected = 0 if expect_exit is None else expect_exit
    if exit_code != expected:
        return "fail"
    if expect_stdout is not None and expect_stdout not in stdout:
        return "fail"
    return "pass"


def tail(text, limit=TAIL_LIMIT):
    """The last `limit` characters of `text`."""
    if text is None:
        return ""
    return text[-limit:]


def result_document(*, candidate, image, packages, uncovered, boots, mode, suite, error=None):
    """Assemble the `results.json` document.

    A run that aborts before it can execute the selected packages is never
    green: an empty or partial package list would otherwise satisfy the
    all-pass predicate and record a failed transport as a successful suite.
    """
    passed = error is None and all(package["status"] == "pass" for package in packages)
    document = {
        "schema": 1,
        "suite": suite,
        "mode": mode,
        "candidate": candidate,
        "image": image,
        "boots": boots,
        "packages": packages,
        "uncovered": list(uncovered),
        "result": "pass" if passed else "fail",
    }
    if error is not None:
        document["error"] = error
    return document


def write_json(path, document):
    """Write `document` as JSON, replacing the file atomically."""
    target = Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    handle, temporary = tempfile.mkstemp(dir=target.parent, prefix=target.name + ".")
    try:
        with os.fdopen(handle, "w", encoding="utf-8") as stream:
            json.dump(document, stream, indent=2, sort_keys=True)
            stream.write("\n")
        os.replace(temporary, target)
    except Exception:
        if os.path.exists(temporary):
            os.remove(temporary)
        raise


def completed_packages(document):
    """Names of the packages a previous checkpoint recorded as green."""
    if not document:
        return set()
    return {
        package["name"]
        for package in document.get("packages", [])
        if package.get("status") == "pass"
    }


def select_packages(packages, completed, only):
    """The packages this run still has to execute."""
    if only:
        known = {package.name for package in packages}
        unknown = sorted(set(only) - known)
        if unknown:
            raise ManifestError(f"package(s) not in the suite: {', '.join(unknown)}")
        return [package for package in packages if package.name in set(only)]
    return [package for package in packages if package.name not in completed]


def uncovered_rows(built, packages):
    """Built pool rows that no suite entry covers."""
    return sorted(set(built) - {package.name for package in packages})


def dest_has_files(dest):
    """Whether a `dest/` tree carries a file or a symlink.

    The build tree is shared read-only input: another lane can rebuild a
    package while the pool is scanned, so a directory listed by one level can
    be gone before the next. `os.walk` ignores an unreadable or vanished
    directory instead of aborting the whole run.
    """
    for directory, subdirectories, filenames in os.walk(dest, followlinks=False):
        if filenames:
            return True
        for name in subdirectories:
            try:
                if (Path(directory) / name).is_symlink():
                    return True
            except OSError:
                continue
    return False


def built_rows(tree):
    """Pool rows whose build tree carries files in `dest/`."""
    root = Path(tree)
    rows = []
    if not root.is_dir():
        return rows
    try:
        entries = sorted(root.iterdir())
    except OSError:
        return rows
    for entry in entries:
        dest = entry / "dest"
        try:
            if not dest.is_dir():
                continue
        except OSError:
            continue
        if dest_has_files(dest):
            rows.append(entry.name)
    return rows


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def channel_dropped(exit_code, stderr):
    """Whether an SSH command lost the guest channel instead of running."""
    if exit_code not in (255, 124):
        return False
    text = stderr.decode("utf-8", "replace") if isinstance(stderr, bytes) else str(stderr)
    markers = (
        "closed by remote host",
        "Connection timed out",
        "Connection reset",
        "kex_exchange_identification",
        "timeout",
    )
    return any(marker in text for marker in markers)


def load_gate_module():
    """Import the S786 gate driver so the runner boots the image the same way."""
    spec = importlib.util.spec_from_file_location("ufs_gate", GATE_MODULE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class Guest:
    """One QEMU guest: console login, SSH command channel and a clean poweroff."""

    def __init__(self, gate, *, accel, smp, esp, disk, out, headless=False):
        self.gate = gate
        self.accel = accel
        self.smp = smp
        self.esp = Path(esp)
        self.disk = Path(disk)
        self.out = Path(out)
        # Guest scratch (a full disk copy and the OVMF variable store) lives in
        # the product build tree, never in the evidence directory.
        self.workspace = REPO_ROOT / "build" / "packages"
        self.headless = headless
        self.process = None
        self.serial = None
        self.port = None
        self.askpass = None
        self.boots = 0

    def start(self, ready_timeout):
        """Boot the image and return True once the SSH channel answers."""
        self.out.mkdir(parents=True, exist_ok=True)
        self.workspace.mkdir(parents=True, exist_ok=True)
        self.boots += 1
        suffix = f"packages-{self.accel}-smp{self.smp}-boot{self.boots}"
        run_disk = self.workspace / f"root-{suffix}.img"
        vars_path = self.workspace / f"ovmf-vars-{suffix}.fd"
        shutil.copyfile(self.disk, run_disk)
        shutil.copyfile(self.gate.OVMF_VARS, vars_path)
        self.port = self.gate.pick_host_port()
        argv = self.gate.qemu_args(
            "x86_64", self.accel, self.smp, str(self.esp), str(run_disk),
            str(vars_path), self.gate.OVMF_CODE, "none", self.port,
        )
        print(f"guest: boot {self.boots} accel={self.accel} smp={self.smp} port={self.port}", flush=True)
        self.process = subprocess.Popen(
            argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, bufsize=0,
        )
        self.serial = self.gate.Serial(self.process, ready_timeout + 300)
        try:
            self.serial.expect(r"^RavenBSD kernel 0\.1 \(x86_64\)", 120, "boot")
            self.serial.expect(r"^svcd: root pivoted to UFS at /$", 180, "ufs-mount")
            self.serial.expect(self.gate.LOGIN_PROMPT, 180, "login")
            self.serial.send(SSH_USER)
            self.serial.expect(self.gate.PASSWORD_PROMPT, 30, "login")
            self.serial.send(SSH_PASSWORD)
            self.serial.expect(self.gate.SHELL_PROMPT, 120, "session")
            self.serial.send("echo K600-SESSION-OK")
            self.serial.expect(r"(?m)^K600-SESSION-OK$", 30, "session")
        except self.gate.GateFailure as error:
            print(f"guest: boot {self.boots} failed at {error.stage}: {error.detail}", flush=True)
            self.stop()
            return False
        self.askpass = self._write_askpass()
        deadline = time.monotonic() + ready_timeout
        while time.monotonic() < deadline:
            self.serial._drain()
            exit_code, output = self.gate.host_ssh(
                self.port, SSH_PASSWORD, "echo K600-SSH-OK", 15, 15
            )
            if exit_code == 0 and "K600-SSH-OK" in output:
                print(f"guest: boot {self.boots} SSH ready", flush=True)
                return True
            if self.process.poll() is not None:
                break
            time.sleep(1)
        print(f"guest: boot {self.boots} SSH channel did not answer", flush=True)
        self.stop()
        return False

    def _write_askpass(self):
        path = self.workspace / "askpass.sh"
        path.write_text(ASKPASS_SCRIPT)
        os.chmod(path, 0o700)
        return path

    def ssh(self, command, payload=None, timeout=120):
        """Run one command over the SSH channel; returns (exit, stdout, stderr)."""
        environment = dict(os.environ)
        environment.update({
            "SSH_ASKPASS": str(self.askpass),
            "SSH_ASKPASS_REQUIRE": "force",
            "DISPLAY": ":0",
            "K600_SSH_PASSWORD": SSH_PASSWORD,
        })
        argv = [
            "ssh", "-T", "-p", str(self.port),
            "-o", "StrictHostKeyChecking=no",
            "-o", "UserKnownHostsFile=/dev/null",
            "-o", "ConnectTimeout=15",
            "-o", "PreferredAuthentications=password",
            "-o", "PubkeyAuthentication=no",
            "-o", "NumberOfPasswordPrompts=1",
            "-o", "LogLevel=ERROR",
            f"{SSH_USER}@127.0.0.1",
            command,
        ]
        try:
            done = subprocess.run(
                argv, input=payload or b"", capture_output=True, timeout=timeout,
                env=environment,
            )
        except subprocess.TimeoutExpired:
            return 124, b"", b"timeout"
        return done.returncode, done.stdout, done.stderr

    def alive(self):
        return self.process is not None and self.process.poll() is None

    def stop(self):
        """Power the guest off cleanly, then make sure QEMU is gone."""
        if self.process is None:
            return
        if self.process.poll() is None and self.serial is not None:
            try:
                self.serial._drain()
                self.serial.send("/sbin/poweroff")
                self.serial.expect(r"(?m)^power: poweroff$", 60, "shutdown")
            except Exception:  # the console may already be gone
                pass
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=10)
        self.process = None

    def kill(self):
        """Hard-kill QEMU: the forced guest death of the resume proof."""
        if self.process is not None and self.process.poll() is None:
            self.process.kill()
            self.process.wait(timeout=10)
        self.process = None


class Runner:
    """Stage packages into a guest and record per-test evidence."""

    def __init__(self, options, gate):
        self.options = options
        self.gate = gate
        self.guest = None
        self.results = []
        self.boots = 0
        self.killed_after = None
        self.image = {}
        self.error = None

    def log(self, message):
        print(f"run: {message}", flush=True)

    def ensure_guest(self):
        if self.guest is not None and self.guest.alive():
            return True
        for _ in range(self.options.boot_attempts):
            guest = Guest(
                self.gate, accel=self.options.accel, smp=self.options.smp,
                esp=self.options.esp, disk=self.options.disk, out=self.options.out,
            )
            if guest.start(self.options.ready_timeout):
                self.guest = guest
                self.boots = guest.boots
                return True
            self.boots = guest.boots
        return False

    def stop_guest(self):
        """Power the guest off and forget it; every exit path runs this."""
        if self.guest is not None:
            self.guest.stop()
            self.guest = None

    def stream(self, spool, data, label, timeout):
        """Write `data` to a guest spool file over SSH stdin; return the attempt count."""
        command = sink_command(spool)
        attempts = 0
        while True:
            attempts += 1
            started = time.monotonic()
            exit_code, stdout, stderr = self.guest.ssh(command, data, timeout=timeout)
            if exit_code == 0:
                return attempts, time.monotonic() - started
            if (
                attempts < self.options.stage_attempts
                and self.guest.alive()
                and channel_dropped(exit_code, stderr)
            ):
                self.log(f"{label} dropped (attempt {attempts}); retrying")
                time.sleep(1)
                continue
            raise ManifestError(
                f"{label} transfer failed: exit={exit_code} "
                f"stdout={stdout[-200:]!r} stderr={stderr[-200:]!r}"
            )

    def bootstrap_tar(self):
        """Copy the built `tar` binary into the guest once."""
        source = Path(self.options.build_tree) / "tar" / "dest" / "usr" / "bin" / "tar"
        if not source.is_file():
            raise ManifestError(f"bootstrap tar binary missing at {source}")
        data = source.read_bytes()
        spool = "/tmp/k600-bootstrap.tar"
        attempts, seconds = self.stream(spool, data, "bootstrap tar", 600)
        command = (
            f"mkdir -p {shquote(TOOLS_DIR)} && "
            f"cat {shquote(spool)} > {shquote(BOOTSTRAP_TAR)} && "
            f"chmod 0755 {shquote(BOOTSTRAP_TAR)} && rm -f {shquote(spool)} && "
            f"wc -c < {shquote(BOOTSTRAP_TAR)}"
        )
        exit_code, stdout, stderr = self.guest.ssh(command, b"", timeout=120)
        if exit_code != 0 or stdout.strip() != str(len(data)).encode():
            raise ManifestError(
                f"bootstrap tar copy failed: exit={exit_code} "
                f"stdout={stdout[-200:]!r} stderr={stderr[-200:]!r}"
            )
        self.log(f"bootstrap tar {len(data)} bytes in {seconds:.1f}s (attempt {attempts})")

    def stage(self, package):
        """Stream one package payload into the guest."""
        if self.options.mode == "installed":
            return [], 0
        payload = build_payload(
            Path(self.options.build_tree) / package.name / "dest", package,
            self.options.scripts_dir,
        )
        package_root = f"{BASE}/{package.name}"
        # The stdin sink is the guest's ramfs spool file, not the UFS extraction:
        # the channel stays drained while the payload is written, and the
        # bootstrap tar then extracts from that file.
        spool = f"/tmp/k600-{package.name}.tar"
        attempts, _ = self.stream(spool, payload, f"  {package.name}:", 900)
        command = extract_command(BOOTSTRAP_TAR, spool, package_root)
        exit_code, stdout, stderr = self.guest.ssh(command, b"", timeout=120)
        if exit_code != 0:
            raise ManifestError(
                f"{package.name}: extraction failed (exit {exit_code}): {stderr.decode('utf-8', 'replace')[-400:]}",
                package.name,
            )
        return resolve_files(Path(self.options.build_tree) / package.name / "dest", package), attempts

    def run_test(self, package, test):
        """Run one test over the SSH channel and return its result row."""
        package_root = "/" if self.options.mode == "installed" else f"{BASE}/{package.name}"
        command = guest_command(package_root, test)
        started = time.monotonic()
        exit_code, stdout, stderr = self.guest.ssh(
            command, test_stdin(test), timeout=test.timeout + SSH_SLACK_SECONDS
        )
        duration = round(time.monotonic() - started, 1)
        text_out = stdout.decode("utf-8", "replace")
        text_err = stderr.decode("utf-8", "replace")
        status = test_verdict(exit_code, text_out, test.expect_exit, test.expect_stdout)
        if exit_code == 124 and "timeout" == text_err.strip():
            status = "fail"
        row = {
            "name": test.name,
            "command": command,
            "argv": list(test.argv) if test.argv else None,
            "script": test.script,
            "stdin": test.stdin,
            "exit": exit_code,
            "expected_exit": 0 if test.expect_exit is None else test.expect_exit,
            "expect_stdout": test.expect_stdout,
            "timeout": test.timeout,
            "duration_s": duration,
            "status": status,
            "stdout_tail": tail(text_out),
            "stderr_tail": tail(text_err),
        }
        self.log(f"  {package.name}/{test.name}: {status} exit={exit_code} ({duration}s)")
        return row

    def run_package(self, package):
        """Stage and test one package; returns its result row."""
        started = time.monotonic()
        staged = []
        attempts = 0
        rows = []
        status = "pass"
        error = None
        try:
            staged, attempts = self.stage(package)
            for test in package.tests:
                row = self.run_test(package, test)
                rows.append(row)
                if row["status"] != "pass":
                    status = "fail"
        except ManifestError as failure:
            status = "error"
            error = str(failure)
            self.log(f"  {package.name}: {error}")
        except OSError as failure:  # SSH channel lost: the guest is gone
            status = "error"
            error = f"guest lost: {failure}"
            self.log(f"  {package.name}: {error}")
        document = {
            "name": package.name,
            "files": staged,
            "stage_attempts": attempts,
            "artifacts": self.artifact_hashes(package, staged),
            "status": status,
            "error": error,
            "duration_s": round(time.monotonic() - started, 1),
            "tests": rows,
        }
        self.results.append(document)
        self.checkpoint()
        return document

    def artifact_hashes(self, package, staged):
        """SHA-256 of every staged artifact, from the build tree."""
        if self.options.mode == "installed":
            return {}
        base = Path(self.options.build_tree) / package.name / "dest"
        digests = {}
        for member in staged:
            path = base / member
            if path.is_file() and not path.is_symlink():
                digests[member] = sha256_file(path)
        return digests

    def checkpoint(self):
        document = self.document()
        write_json(Path(self.options.out) / "results.json", document)
        write_markdown(Path(self.options.out) / "results.md", document)

    def document(self):
        document = result_document(
            candidate=self.options.candidate,
            image=self.image,
            packages=self.results,
            uncovered=self.uncovered,
            boots=self.boots,
            mode=self.options.mode,
            suite=self.options.suite,
            error=self.error,
        )
        if self.killed_after is not None:
            document["killed_after_packages"] = self.killed_after
        return document

    def run(self, packages):
        """Execute the remaining packages; returns the process exit status."""
        self.uncovered = uncovered_rows(self.built, packages)
        if self.uncovered:
            self.log(f"{len(self.uncovered)} built pool row(s) have no suite entry: "
                     + ", ".join(self.uncovered[:10]) + (" ..." if len(self.uncovered) > 10 else ""))
        if self.options.require_coverage and self.uncovered:
            raise ManifestError(
                "uncovered built pool rows: " + ", ".join(self.uncovered)
            )
        if self.options.mode == "stage" and packages:
            if not self.ensure_guest():
                self.log("no guest boot reached the SSH channel")
                self.error = "no guest boot reached the SSH channel"
                self.checkpoint()
                return 1
            try:
                self.bootstrap_tar()
            except ManifestError as failure:
                self.log(str(failure))
                self.error = str(failure)
                self.stop_guest()
                self.checkpoint()
                return 1
        completed = 0
        for package in packages:
            if not self.ensure_guest():
                self.log(f"{package.name}: no guest available")
                nested = {
                    "name": package.name, "files": [], "artifacts": {},
                    "status": "error", "error": "no guest boot", "duration_s": 0, "tests": [],
                }
                self.results.append(nested)
                self.checkpoint()
                continue
            document = self.run_package(package)
            if document["status"] == "error" and self.guest is not None and not self.guest.alive():
                self.log(f"{package.name}: guest died; rebooting and retrying once")
                self.results.pop()
                self.guest.stop()
                if self.ensure_guest():
                    document = self.run_package(package)
            completed += 1
            if self.options.kill_after and completed >= self.options.kill_after:
                self.log(f"killing the guest after {completed} package(s) for the resume proof")
                self.killed_after = completed
                if self.guest is not None:
                    self.guest.kill()
                self.checkpoint()
                return 0
        self.checkpoint()
        result = self.document()["result"]
        self.log(f"suite {self.options.suite}: {result} ({len(self.results)} packages)")
        return 0 if result == "pass" else 1
def write_markdown(path, document):
    """Write the human-readable summary beside the JSON document."""
    lines = [
        "# Guest package smoke results",
        "",
        f"Suite: {document['suite']}  Mode: {document['mode']}  Boots: {document['boots']}",
        f"Candidate: {document['candidate']}",
        f"Image: {document['image'].get('path', '')} sha256={document['image'].get('sha256', '')}",
        f"Result: **{document['result']}**",
        "",
        "| Package | Status | Tests | Duration |",
        "|---|---|---|---|",
    ]
    for package in document["packages"]:
        passed = sum(1 for test in package["tests"] if test["status"] == "pass")
        lines.append(
            f"| {package['name']} | {package['status']} | {passed}/{len(package['tests'])} | {package['duration_s']}s |"
        )
    lines.extend(["", "## Tests", ""])
    for package in document["packages"]:
        for test in package["tests"]:
            lines.append(f"### {package['name']}/{test['name']}: {test['status']}")
            lines.append("")
            lines.append(f"Command: `{test['command']}`")
            lines.append(
                f"Exit {test['exit']} (expected {test['expected_exit']}), {test['duration_s']}s"
            )
            if test["stdout_tail"]:
                lines.extend(["", "stdout:", "```", test["stdout_tail"].rstrip(), "```"])
            if test["stderr_tail"]:
                lines.extend(["", "stderr:", "```", test["stderr_tail"].rstrip(), "```"])
        if package.get("error"):
            lines.extend(["", f"Error: {package['error']}"])
    if document["uncovered"]:
        lines.extend(["", "## Uncovered built rows", ""])
        lines.append(", ".join(document["uncovered"]))
    path.write_text("\n".join(lines) + "\n")


def parse_args(argv):
    parser = argparse.ArgumentParser(prog="tests/packages/run.py")
    parser.add_argument("--suite", required=True, help="suite name under tests/packages/suites")
    parser.add_argument("--accel", default="kvm", choices=("kvm", "tcg"))
    parser.add_argument("--smp", default=2, type=int)
    parser.add_argument("--package", action="append", default=[], help="run only this package")
    parser.add_argument("--installed", action="store_true",
                        help="run the manifests against the image's installed paths")
    parser.add_argument("--resume", metavar="RESULTS",
                        help="skip packages a previous results.json recorded as green")
    parser.add_argument("--build-tree", default=DEFAULT_BUILD_TREE)
    parser.add_argument("--esp", default=str(DEFAULT_ESP))
    parser.add_argument("--disk", default=str(DEFAULT_IMAGE))
    parser.add_argument("--out", default=None)
    parser.add_argument("--candidate", default="local")
    parser.add_argument("--ready-timeout", type=int, default=120)
    parser.add_argument("--boot-attempts", type=int, default=3)
    parser.add_argument("--stage-attempts", type=int, default=2,
                        help="retry a staging transfer that lost the SSH channel")
    parser.add_argument("--kill-after", type=int, default=0,
                        help="kill the guest after N packages (resume proof)")
    parser.add_argument("--require-coverage", action="store_true",
                        help="fail when a built pool row has no suite entry")
    return parser.parse_args(argv)


def main(argv):
    options = parse_args(argv)
    options.scripts_dir = SCRIPTS / options.suite
    if options.out is None:
        options.out = str(REPO_ROOT / "build" / "packages" / options.suite)
    options.out = Path(options.out)
    options.mode = "installed" if options.installed else "stage"
    manifest = SUITES / f"{options.suite}.toml"
    try:
        packages = load_manifest(manifest)
    except ManifestError as failure:
        print(f"run: {failure}", file=sys.stderr)
        return 2
    previous = None
    if options.resume:
        try:
            previous = json.loads(Path(options.resume).read_text())
        except (OSError, json.JSONDecodeError) as failure:
            print(f"run: cannot resume from {options.resume}: {failure}", file=sys.stderr)
            return 2
    try:
        selected = select_packages(packages, completed_packages(previous), options.package)
    except ManifestError as failure:
        print(f"run: {failure}", file=sys.stderr)
        return 2
    gate = load_gate_module()
    runner = Runner(options, gate)
    runner.built = [] if options.mode == "installed" else built_rows(options.build_tree)
    runner.uncovered = uncovered_rows(runner.built, packages)
    if Path(options.disk).is_file():
        runner.image = {"path": str(options.disk), "sha256": sha256_file(options.disk)}
    print(
        f"run: suite={options.suite} mode={options.mode} packages={len(selected)}/{len(packages)} "
        f"accel={options.accel} smp={options.smp}",
        flush=True,
    )
    try:
        return runner.run(selected)
    finally:
        runner.stop_guest()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
