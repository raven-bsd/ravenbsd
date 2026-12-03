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
import struct
import subprocess
import sys
import tarfile
import tempfile
import time
from collections import deque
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

# The ELF runtime closure (K600-142). A staged package is a dest/ tree copied
# under /opt/k600/<name>; its DT_NEEDED entries are resolved against the pool's
# own dest/ library directories and staged into the guest's /lib, the loader's
# first default directory and the one that carries the base libc.so.1. The
# 0.1.0 image's loader searches only the first LD_LIBRARY_PATH entry and never
# falls back to the defaults (K600-142 probe; fixed by K600-139 in a newer
# image), so the staged closure has to sit in that one directory.
GUEST_LIBRARY_DIR = "/lib"
GUEST_LIBRARY_DIRS = ("/lib", "/usr/lib", "/usr/local/lib")
SPOOL_DIR = BASE + "/_spool"
CHUNK_SPOOL = "/tmp/k600-spool-chunk"
SPOOL_CHUNK = 8 << 20
DIRECT_SPOOL_LIMIT = 1 << 20
EXTRACT_BYTES_PER_SECOND = 50_000
LIBRARY_DIRS = ("usr/lib", "lib", "usr/lib64", "lib64")
ELF_MAGIC = b"\x7fELF"
ELF_CLASS_32 = 1
ELF_CLASS_64 = 2
ELF_DATA_LE = 1
ELF_DATA_BE = 2
PT_LOAD = 1
PT_DYNAMIC = 2
DT_NULL = 0
DT_NEEDED = 1
DT_STRTAB = 5
DT_STRSZ = 10
DT_SONAME = 14

ASKPASS_SCRIPT = '#!/bin/sh\nprintf "%s\\n" "$K600_SSH_PASSWORD"\n'


class ManifestError(Exception):
    """A suite manifest entry is malformed or names something that does not exist."""

    def __init__(self, message, package=None, path=None):
        super().__init__(message)
        self.package = package
        self.path = path


class ElfError(ValueError):
    """A staged ELF image is truncated, malformed or not an ELF at all."""


class TransferDropped(Exception):
    """One stage transfer lost the guest channel; the caller may restart it."""


@dataclass(frozen=True)
class ElfInfo:
    """The dynamic linker names recorded in one ELF image."""

    needed: tuple[str, ...]
    soname: str | None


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


def guest_command(pkg_root, test, library_path_value=None):
    """Return the remote shell command that runs one test from the package root."""
    prefix = f"cd {shquote(pkg_root)} && PKG_ROOT={shquote(pkg_root)}"
    if library_path_value is not None:
        prefix += f" LD_LIBRARY_PATH={shquote(library_path_value)}"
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


def is_elf(data):
    """Whether `data` starts with the ELF magic."""
    return len(data) >= 4 and data[:4] == ELF_MAGIC


def _elf_uint(data, offset, size, byteorder):
    if offset < 0 or size < 0 or offset + size > len(data):
        raise ElfError(f"ELF field at {offset} (+{size}) exceeds {len(data)} bytes")
    return int.from_bytes(data[offset:offset + size], byteorder)


def _elf_string(data, offset, limit):
    if offset < 0 or offset >= limit:
        raise ElfError(f"ELF string offset {offset} is outside the string table")
    end = data.find(b"\0", offset, limit)
    if end < 0:
        raise ElfError("ELF string is not NUL-terminated")
    try:
        return data[offset:end].decode("utf-8")
    except UnicodeDecodeError as error:
        raise ElfError(f"ELF string is not UTF-8: {error}") from error


def _elf_vaddr_to_offset(segments, vaddr):
    for _, p_offset, p_vaddr, p_filesz in segments:
        if p_vaddr <= vaddr < p_vaddr + p_filesz:
            return p_offset + (vaddr - p_vaddr)
    raise ElfError(f"no PT_LOAD segment maps the vaddr {vaddr:#x}")


def elf_info(data):
    """Return the `DT_NEEDED` sonames and `DT_SONAME` of one ELF image.

    The dynamic section is read through `PT_DYNAMIC` and its string table is
    located through the `PT_LOAD` segment that maps `DT_STRTAB`, so stripped
    images without section headers still parse.
    """
    if not is_elf(data):
        raise ElfError("not an ELF image")
    if len(data) < 16:
        raise ElfError("truncated ELF identification")
    klass = data[4]
    encoding = data[5]
    if klass not in (ELF_CLASS_32, ELF_CLASS_64):
        raise ElfError(f"unsupported ELF class {klass}")
    if encoding not in (ELF_DATA_LE, ELF_DATA_BE):
        raise ElfError(f"unsupported ELF data encoding {encoding}")
    byteorder = "little" if encoding == ELF_DATA_LE else "big"
    if klass == ELF_CLASS_64:
        phoff = _elf_uint(data, 32, 8, byteorder)
        phentsize = _elf_uint(data, 54, 2, byteorder)
        phnum = _elf_uint(data, 56, 2, byteorder)
        minimum = 56
    else:
        phoff = _elf_uint(data, 28, 4, byteorder)
        phentsize = _elf_uint(data, 42, 2, byteorder)
        phnum = _elf_uint(data, 44, 2, byteorder)
        minimum = 32
    if phnum == 0:
        return ElfInfo((), None)
    if phentsize < minimum:
        raise ElfError(f"program header entry size {phentsize} is below {minimum}")
    segments = []
    for index in range(phnum):
        offset = phoff + index * phentsize
        p_type = _elf_uint(data, offset, 4, byteorder)
        if klass == ELF_CLASS_64:
            p_offset = _elf_uint(data, offset + 8, 8, byteorder)
            p_vaddr = _elf_uint(data, offset + 16, 8, byteorder)
            p_filesz = _elf_uint(data, offset + 32, 8, byteorder)
        else:
            p_offset = _elf_uint(data, offset + 4, 4, byteorder)
            p_vaddr = _elf_uint(data, offset + 8, 4, byteorder)
            p_filesz = _elf_uint(data, offset + 16, 4, byteorder)
        segments.append((p_type, p_offset, p_vaddr, p_filesz))
    dynamic = [segment for segment in segments if segment[0] == PT_DYNAMIC]
    if not dynamic:
        return ElfInfo((), None)
    _, dyn_offset, _, dyn_size = dynamic[0]
    if dyn_offset + dyn_size > len(data):
        raise ElfError("truncated PT_DYNAMIC segment")
    entry_size = 16 if klass == ELF_CLASS_64 else 8
    tag_size = 8 if klass == ELF_CLASS_64 else 4
    needed_offsets = []
    soname_offset = None
    strtab_vaddr = None
    strtab_size = None
    for offset in range(dyn_offset, dyn_offset + dyn_size - entry_size + 1, entry_size):
        tag = _elf_uint(data, offset, tag_size, byteorder)
        value = _elf_uint(data, offset + tag_size, tag_size, byteorder)
        if tag == DT_NULL:
            break
        if tag == DT_NEEDED:
            needed_offsets.append(value)
        elif tag == DT_SONAME:
            soname_offset = value
        elif tag == DT_STRTAB:
            strtab_vaddr = value
        elif tag == DT_STRSZ:
            strtab_size = value
    if not needed_offsets and soname_offset is None:
        return ElfInfo((), None)
    if strtab_vaddr is None:
        raise ElfError("DT_NEEDED/DT_SONAME without DT_STRTAB")
    strtab_offset = _elf_vaddr_to_offset(segments, strtab_vaddr)
    limit = len(data)
    if strtab_size is not None:
        limit = min(limit, strtab_offset + strtab_size)
    if limit < strtab_offset:
        raise ElfError("DT_STRTAB starts beyond its DT_STRSZ")
    needed = tuple(
        _elf_string(data, strtab_offset + entry, limit) for entry in needed_offsets
    )
    soname = None
    if soname_offset is not None:
        soname = _elf_string(data, strtab_offset + soname_offset, limit)
    return ElfInfo(needed, soname)


def parse_guest_libraries(text):
    """Map the guest's installed library names to their absolute guest paths.

    The guest prints a `D:<dir>` marker before each directory listing so the
    runner knows where a name lives without assuming the image layout. The first
    directory that carries a name wins, matching the loader search order.
    """
    libraries = {}
    directory = None
    for line in text.splitlines():
        line = line.strip()
        if not line:
            continue
        if line.startswith("D:"):
            directory = line[2:].strip()
            continue
        if directory and line not in libraries:
            libraries[line] = f"{directory.rstrip('/')}/{line}"
    return libraries


@dataclass(frozen=True)
class Provider:
    """One `dest/` file that satisfies a soname."""

    row: str
    member: str
    real: Path


@dataclass(frozen=True)
class ClosureRow:
    """One resolved runtime dependency, as recorded in `results.json`."""

    soname: str
    provider: str
    member: str
    sha256: str | None = None
    staged: str | None = None

    def document(self):
        return {
            "soname": self.soname,
            "provider": self.provider,
            "member": self.member,
            "sha256": self.sha256,
            "staged": self.staged,
        }


@dataclass(frozen=True)
class RuntimeClosure:
    """The resolved dependency closure and the files that carry it."""

    rows: tuple[ClosureRow, ...]
    files: tuple[tuple[str, Path], ...]


def _elf_cached(path, cache):
    key = str(path)
    if key in cache:
        return cache[key]
    try:
        with open(path, "rb") as handle:
            data = handle.read()
    except OSError as error:
        raise ManifestError(f"cannot read {path}: {error}") from error
    info = None
    if is_elf(data):
        try:
            info = elf_info(data)
        except ElfError as error:
            raise ManifestError(f"{path}: {error}") from error
    cache[key] = info
    return info


def provider_index(dest_root, row, cache):
    """Map every library name and ELF soname under one row's `dest/` to a file.

    A file is indexed by its file name and, for ELF files, by its `DT_SONAME`.
    The package pool installs versioned files with a soname symlink, but a row
    that ships only the versioned name is still resolvable.
    """
    root = Path(dest_root)
    try:
        root_resolved = root.resolve()
    except OSError:
        return {}
    index = {}
    for libdir in LIBRARY_DIRS:
        try:
            entries = sorted((root / libdir).iterdir())
        except OSError:
            continue
        candidates = []
        for entry in entries:
            try:
                if entry.is_dir() and not entry.is_symlink():
                    continue
                real = entry.resolve()
            except (OSError, RuntimeError):
                continue
            if not real.is_file() or not real.is_relative_to(root_resolved):
                continue
            provider = Provider(row, f"{libdir}/{entry.name}", real)
            index.setdefault(entry.name, provider)
            candidates.append((provider, real))
        # An exact file name wins over another file's DT_SONAME, so the closure
        # records the versioned symlink the pool actually installs for a name.
        for provider, real in candidates:
            info = _elf_cached(real, cache)
            if info is not None and info.soname:
                index.setdefault(info.soname, provider)
    return index


def pool_index(build_tree, cache=None):
    """Map the library names of every built pool row, deterministically."""
    root = Path(build_tree)
    cache = {} if cache is None else cache
    index = {}
    try:
        entries = sorted(root.iterdir())
    except OSError:
        return index
    for entry in entries:
        dest = entry / "dest"
        try:
            if not dest.is_dir():
                continue
        except OSError:
            continue
        for name, provider in provider_index(dest, entry.name, cache).items():
            index.setdefault(name, provider)
    return index


def _staged_elf_info(path, root, cache):
    try:
        real = path.resolve()
    except (OSError, RuntimeError):
        raise ManifestError(f"cannot resolve staged file {path}") from None
    if not real.is_relative_to(root):
        raise ManifestError(f"staged file {path} escapes the package dest tree")
    if not real.is_file():
        raise ManifestError(f"staged file {path} is not a regular file")
    return _elf_cached(real, cache)


def resolve_runtime(build_tree, package, staged, guest_libraries=None, pool=None):
    """Resolve the staged ELF `DT_NEEDED` closure of one package.

    A soname is satisfied by the package's own `dest/` first, then by a pool
    row's `dest/usr/lib`/`dest/lib`/`dest/usr/lib64`/`dest/lib64`, then by the
    guest image's installed libraries. Anything else is a hard error naming the
    package and the soname; no row is skipped and no host library is used.
    """
    tree = Path(build_tree)
    dest = tree / package.name / "dest"
    cache = {}
    try:
        dest_resolved = dest.resolve()
    except OSError as error:
        raise ManifestError(
            f"no dest tree for `{package.name}` at {dest}", package.name
        ) from error
    own = provider_index(dest, package.name, cache)
    if pool is None:
        pool = pool_index(tree)
    guest = guest_libraries or {}
    resolved = set()
    rows = []
    files = []
    pending = deque()
    for member in staged:
        info = _staged_elf_info(dest / member, dest_resolved, cache)
        if info is not None:
            pending.extend(info.needed)
    while pending:
        soname = pending.popleft()
        if soname in resolved:
            continue
        if "/" in soname or soname in (".", ".."):
            raise ManifestError(
                f"{package.name}: `{soname}` is not a plain library name",
                package.name,
            )
        provider = own.get(soname) or pool.get(soname)
        if provider is not None:
            resolved.add(soname)
            rows.append(ClosureRow(
                soname, provider.row, provider.member, sha256_file(provider.real),
                f"{GUEST_LIBRARY_DIR}/{soname}",
            ))
            files.append((soname, provider.real))
            info = _elf_cached(provider.real, cache)
            if info is not None:
                pending.extend(info.needed)
            continue
        if soname in guest:
            resolved.add(soname)
            rows.append(ClosureRow(soname, "@guest", guest[soname]))
            continue
        raise ManifestError(
            f"{package.name}: no provider for `{soname}` in the package pool "
            f"or the guest image",
            package.name,
        )
    return RuntimeClosure(tuple(rows), tuple(files))


def library_path(package_root):
    """The per-test `LD_LIBRARY_PATH`: the one staged directory the loader reads.

    On the 0.1.0 image the loader searches only the first `LD_LIBRARY_PATH`
    entry and never falls back to its defaults (measured by the K600-142 guest
    probe; fixed by K600-139 in a newer image). The closure is therefore staged
    into `/lib`, which also carries the base `libc.so.1`, and every test is
    pointed at that one directory. `package_root` stays in the signature so the
    recorded path is bound to the same call site as the package document.
    """
    del package_root
    return GUEST_LIBRARY_DIR


def spool_path(name, suffix=".tar"):
    """The guest spool file for one stage payload, on the writable UFS root."""
    return f"{SPOOL_DIR}/{name}{suffix}"


def extraction_timeout(size):
    """A proportional tar-extraction cap for a payload of `size` bytes.

    OBSERVED on the 0.1.0 image (K600-142 probe): appending a 4 MiB spool takes
    about 26 s of guest work, roughly 160 KiB/s. The cap uses a conservative
    50 KiB/s floor, with 120 s for small payloads.
    """
    return max(120, size // EXTRACT_BYTES_PER_SECOND)


def runtime_document(closure, package_root):
    """The `runtime` member recorded in `results.json` for one package."""
    return {
        "library_path": library_path(package_root),
        "closure": [row.document() for row in closure.rows],
    }


def build_library_payload(libraries):
    """Build the flat tar payload of closure files for the guest library dir."""
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w") as archive:
        for soname in sorted(libraries):
            source = Path(libraries[soname])
            info = archive.gettarinfo(str(source), arcname=soname)
            info.mode = 0o755
            info = _tar_filter(info)
            with open(source, "rb") as handle:
                archive.addfile(info, handle)
    return buffer.getvalue()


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


def transport_failure(error):
    """Whether a package error is the guest transport, not the package result.

    The 0.1.0 image loses its SSH service or reports UFS `Input/output error`
    under host I/O pressure; that is not a package verdict. The runner reboots
    the guest and runs the row once more instead of recording a transport error
    as the package's result.
    """
    if not error:
        return False
    text = str(error)
    return any(marker in text for marker in (
        "transfer failed",
        "chunk",
        "spool",
        "Connection",
        "kex_exchange",
        "Input/output error",
        "extraction failed",
        "guest lost",
        "guest channel was lost",
    ))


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
        self.libraries = {}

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
                try:
                    self.libraries = self.read_libraries()
                except ManifestError as error:
                    print(f"guest: boot {self.boots} {error}", flush=True)
                    self.stop()
                    return False
                print(f"guest: boot {self.boots} SSH ready", flush=True)
                return True
            if self.process.poll() is not None:
                break
            time.sleep(1)
        print(f"guest: boot {self.boots} SSH channel did not answer", flush=True)
        self.stop()
        return False

    def read_libraries(self):
        """Snapshot the libraries the guest image already provides.

        The snapshot is taken once at boot, before any package is staged, so a
        later staged file cannot hide a genuinely missing provider. The loader
        search order (`/lib`, `/usr/lib`, `/usr/local/lib`) decides the mapping.
        """
        command = (
            "for d in " + " ".join(GUEST_LIBRARY_DIRS) + "; do "
            "printf 'D:%s\\n' \"$d\"; ls -1 \"$d\" 2>/dev/null; done; true"
        )
        exit_code, stdout, stderr = self.ssh(command, b"", timeout=60)
        if exit_code != 0:
            raise ManifestError(
                f"guest library inventory failed: exit={exit_code} "
                f"stderr={stderr[-200:]!r}"
            )
        return parse_guest_libraries(stdout.decode("utf-8", "replace"))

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
                try:
                    self.process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    # A QEMU stuck in the host's I/O wait is reaped by the
                    # kernel when the write completes; the run has its rows.
                    pass
        self.process = None

    def kill(self):
        """Hard-kill QEMU: the forced guest death of the resume proof."""
        if self.process is not None and self.process.poll() is None:
            self.process.kill()
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                pass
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
        self.providers = None
        self.boot_error = None

    def log(self, message):
        print(f"run: {message}", flush=True)

    def ensure_guest(self):
        if self.guest is not None and self.guest.alive():
            return True
        self.boot_error = None
        for _ in range(self.options.boot_attempts):
            guest = Guest(
                self.gate, accel=self.options.accel, smp=self.options.smp,
                esp=self.options.esp, disk=self.options.disk, out=self.options.out,
            )
            if guest.start(self.options.ready_timeout):
                self.guest = guest
                self.boots = guest.boots
                try:
                    self.prepare_spool()
                    self.bootstrap_tar()
                except ManifestError as failure:
                    self.boot_error = str(failure)
                    self.log(f"guest: boot {guest.boots} provisioning failed: {failure}")
                    guest.stop()
                    self.guest = None
                    continue
                return True
            self.boots = guest.boots
        return False

    def stop_guest(self):
        """Power the guest off and forget it; every exit path runs this."""
        if self.guest is not None:
            self.guest.stop()
            self.guest = None

    def _stream_chunk(self, chunk, label, timeout):
        """Stream one bounded chunk into the ramfs ring buffer."""
        attempts = 0
        while True:
            attempts += 1
            exit_code, stdout, stderr = self.guest.ssh(
                sink_command(CHUNK_SPOOL), chunk, timeout=timeout
            )
            if exit_code == 0:
                return
            if (
                attempts < self.options.stage_attempts
                and self.guest.alive()
                and channel_dropped(exit_code, stderr)
            ):
                self.log(f"{label} chunk dropped (attempt {attempts}); retrying")
                time.sleep(1)
                continue
            raise TransferDropped(
                f"{label} chunk transfer failed: exit={exit_code} "
                f"stdout={stdout[-200:]!r} stderr={stderr[-200:]!r}"
            )

    def _chunked_transfer(self, spool, data, label, timeout):
        """Write `data` to `spool` through the bounded ramfs ring buffer.

        The guest drops the channel on a multi-megabyte stream written straight
        into UFS (K600-123), and the 16 MiB `/tmp` ramfs cannot hold a large
        payload whole (K600-142-R05). Each `SPOOL_CHUNK` therefore lands in the
        ramfs ring buffer first and is appended to the UFS spool locally, so the
        persistent payload is on the root disk and ramfs use stays bounded.
        """
        total = len(data)
        chunks = [
            data[start:start + SPOOL_CHUNK] for start in range(0, total, SPOOL_CHUNK)
        ] or [b""]
        for index, chunk in enumerate(chunks):
            self._stream_chunk(chunk, label, timeout)
            redirect = ">" if index == 0 else ">>"
            command = (
                f"cat {shquote(CHUNK_SPOOL)} {redirect} {shquote(spool)} && "
                f"rm -f {shquote(CHUNK_SPOOL)}"
            )
            last = index == len(chunks) - 1
            if last:
                command += f" && wc -c < {shquote(spool)}"
            exit_code, stdout, stderr = self.guest.ssh(command, b"", timeout=timeout)
            if exit_code != 0:
                raise TransferDropped(
                    f"{label} spool append failed: exit={exit_code} "
                    f"stderr={stderr[-200:]!r}"
                )
            if last and stdout.strip() != str(total).encode():
                raise TransferDropped(
                    f"{label} spool size mismatch: got {stdout.strip()!r}, "
                    f"expected {total}"
                )

    def stream(self, spool, data, label, timeout):
        """Write `data` to a guest spool file on the UFS root; return attempts and seconds."""
        started = time.monotonic()
        attempts = 0
        while True:
            attempts += 1
            try:
                if len(data) <= DIRECT_SPOOL_LIMIT:
                    exit_code, stdout, stderr = self.guest.ssh(
                        sink_command(spool), data, timeout=timeout
                    )
                    if exit_code == 0:
                        return attempts, time.monotonic() - started
                    if not (
                        self.guest.alive()
                        and channel_dropped(exit_code, stderr)
                    ):
                        raise ManifestError(
                            f"{label} transfer failed: exit={exit_code} "
                            f"stdout={stdout[-200:]!r} stderr={stderr[-200:]!r}"
                        )
                    raise TransferDropped(
                        f"{label} transfer dropped: exit={exit_code} "
                        f"stderr={stderr[-200:]!r}"
                    )
                self._chunked_transfer(spool, data, label, timeout)
                return attempts, time.monotonic() - started
            except TransferDropped as drop:
                if attempts < self.options.stage_attempts and self.guest.alive():
                    self.log(f"{drop}; restarting the transfer (attempt {attempts})")
                    time.sleep(1)
                    continue
                raise ManifestError(str(drop)) from drop

    def prepare_spool(self):
        """Create the UFS spool directory before the first payload is streamed."""
        command = f"mkdir -p {shquote(SPOOL_DIR)}"
        exit_code, stdout, stderr = self.guest.ssh(command, b"", timeout=60)
        if exit_code != 0:
            raise ManifestError(
                f"cannot create the guest spool directory {SPOOL_DIR}: "
                f"exit={exit_code} stderr={stderr[-200:]!r}"
            )

    def bootstrap_tar(self):
        """Copy the built `tar` binary into the guest once."""
        source = Path(self.options.build_tree) / "tar" / "dest" / "usr" / "bin" / "tar"
        if not source.is_file():
            raise ManifestError(f"bootstrap tar binary missing at {source}")
        data = source.read_bytes()
        spool = spool_path("bootstrap")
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
        """Stream one package payload and its runtime closure into the guest."""
        if self.options.mode == "installed":
            return [], 0, None
        tree = Path(self.options.build_tree)
        dest = tree / package.name / "dest"
        members = resolve_files(dest, package)
        if self.providers is None:
            self.providers = pool_index(tree)
        closure = resolve_runtime(
            tree, package, members, self.guest.libraries, pool=self.providers,
        )
        payload = build_payload(dest, package, self.options.scripts_dir)
        package_root = f"{BASE}/{package.name}"
        # The persistent spool is a guest file on the UFS root, not the 16 MiB
        # /tmp ramfs. A payload larger than /tmp (python3's 20.9 MiB libpython,
        # cmake's 19 MiB binary) is carried through the bounded ramfs ring
        # buffer by `stream`; the bootstrap tar then extracts from the UFS file.
        spool = spool_path(package.name)
        attempts, _ = self.stream(spool, payload, f"  {package.name}:", 900)
        command = extract_command(BOOTSTRAP_TAR, spool, package_root)
        exit_code, stdout, stderr = self.guest.ssh(
            command, b"", timeout=extraction_timeout(len(payload))
        )
        if exit_code != 0:
            raise ManifestError(
                f"{package.name}: extraction failed (exit {exit_code}): {stderr.decode('utf-8', 'replace')[-400:]}",
                package.name,
            )
        if closure.files:
            library_payload = build_library_payload(dict(closure.files))
            library_spool = spool_path(f"{package.name}-libs")
            self.stream(library_spool, library_payload, f"  {package.name} libs:", 900)
            command = extract_command(BOOTSTRAP_TAR, library_spool, GUEST_LIBRARY_DIR)
            exit_code, stdout, stderr = self.guest.ssh(
                command, b"", timeout=extraction_timeout(len(library_payload))
            )
            if exit_code != 0:
                raise ManifestError(
                    f"{package.name}: runtime closure extraction failed "
                    f"(exit {exit_code}): {stderr.decode('utf-8', 'replace')[-400:]}",
                    package.name,
                )
            self.log(
                f"  {package.name}: staged {len(closure.files)} runtime library file(s)"
            )
        return members, attempts, closure

    def run_test(self, package, test):
        """Run one test over the SSH channel and return its result row."""
        package_root = "/" if self.options.mode == "installed" else f"{BASE}/{package.name}"
        command = guest_command(
            package_root, test,
            library_path(package_root) if self.options.mode == "stage" else None,
        )
        started = time.monotonic()
        exit_code, stdout, stderr = self.guest.ssh(
            command, test_stdin(test), timeout=test.timeout + SSH_SLACK_SECONDS
        )
        duration = round(time.monotonic() - started, 1)
        text_out = stdout.decode("utf-8", "replace")
        text_err = stderr.decode("utf-8", "replace")
        if channel_dropped(exit_code, stderr):
            raise ManifestError(
                f"{package.name}/{test.name}: the guest channel was lost during "
                f"the test: {text_err.strip()[-200:] or 'no stderr'}",
                package.name,
            )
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
        runtime = None
        rows = []
        status = "pass"
        error = None
        try:
            staged, attempts, runtime = self.stage(package)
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
            "runtime": (
                None if runtime is None
                else runtime_document(runtime, f"{BASE}/{package.name}")
            ),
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
        self.checkpoint_serial()

    def checkpoint_serial(self):
        """Keep the guest console transcript beside the results.

        The loader writes its `cannot load ...` line to the serial console, not
        the process stderr, so the transcript is the only exact evidence for a
        load failure.
        """
        if self.guest is None or self.guest.serial is None:
            return
        self.guest.serial._drain()
        (Path(self.options.out) / "serial.log").write_text(self.guest.serial.text)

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
                detail = f": {self.boot_error}" if self.boot_error else ""
                self.log(f"no guest boot reached the SSH channel{detail}")
                self.error = f"no guest boot reached the SSH channel{detail}"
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
            retry = document["status"] == "error" and (
                self.guest is None
                or not self.guest.alive()
                or transport_failure(document.get("error"))
            )
            if retry:
                self.log(
                    f"{package.name}: {document.get('error')}; "
                    "rebooting the guest and retrying the row once"
                )
                self.results.pop()
                if self.guest is not None:
                    self.guest.kill()
                    self.guest = None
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
        runtime = package.get("runtime")
        if runtime:
            lines.extend(["", "Runtime closure:", ""])
            for row in runtime["closure"]:
                lines.append(
                    f"- `{row['soname']}` <- {row['provider']} "
                    f"(`{row['member']}`, staged at `{row['staged']}`)"
                )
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
