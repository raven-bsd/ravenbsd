#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Check two Linux KPI host add-on packages and the GPL boundary.

The checker is the acceptance test of P4-HOST-BUILD. It proves that two clean
builds produced the same manifest, that every staged file still matches its
manifest hash, that the manifest inputs match the product revision and the
read-only Linux donor, that the host starts and prints its usage without QEMU,
and that the base tree contains no GPL driver object or symbol.

Usage:
    python3 tests/host-build/check.py --a DIR --b DIR [--repo DIR] [--donor DIR]
    python3 tests/host-build/check.py --self-test
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile

SCHEMA = "ravenbsd-host-build/1"
PACKAGE = "linux-kpi-host"
DRIVER_PATH = "drivers/net/ethernet/intel/e1000"
REQUIRED_FILES = {
    "NOTICE",
    "bin/linux-kpi",
    "bin/linux-kpi-host",
    "licenses/BSD-3-Clause.txt",
    "licenses/GPL-2.0",
}


class CheckError(Exception):
    """A checked contract was violated."""


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def run(argv, cwd=None):
    return subprocess.run(
        argv,
        cwd=cwd,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        check=False,
    )


def git(repo, *args):
    completed = run(["git", "-C", repo, *args])
    if completed.returncode != 0:
        raise CheckError(
            "git -C %s %s failed: %s"
            % (repo, " ".join(args), completed.stdout.decode("utf-8", "replace").strip())
        )
    return completed.stdout


def donor_blob(donor, revision, path):
    return git(donor, "cat-file", "blob", "%s:%s" % (revision, path))


def tracked_files(repo):
    raw = git(repo, "ls-files", "-z")
    return [item for item in raw.decode("utf-8", "replace").split("\0") if item]


def is_elf(path):
    try:
        with open(path, "rb") as handle:
            return handle.read(4) == b"\x7fELF"
    except OSError:
        return False


def nm_symbols(path):
    completed = run(["nm", "-P", "-A", path])
    if completed.returncode != 0:
        raise CheckError("nm failed for %s" % path)
    return completed.stdout.decode("utf-8", "replace")


def driver_symbols(path):
    return [token for token in re.split(r"\s+", nm_symbols(path)) if token.startswith("e1000_")]


def normalise_mode(text):
    if not isinstance(text, str) or not re.fullmatch(r"[0-7]{3,4}", text):
        raise CheckError("invalid mode %r" % (text,))
    return int(text, 8)


def resolve_donor(repo):
    candidates = [
        os.path.join(repo, "..", "..", "ravenbsd-resources", "linux"),
        os.path.join(repo, "..", "ravenbsd-resources", "linux"),
        os.path.join(repo, "..", "..", "..", "ravenbsd-resources", "linux"),
    ]
    for candidate in candidates:
        if os.path.isdir(os.path.join(candidate, DRIVER_PATH)):
            return os.path.abspath(candidate)
    raise CheckError("ravenbsd-resources/linux not found next to %s" % repo)


def load_manifest(package):
    path = os.path.join(package, "manifest.json")
    if not os.path.isfile(path):
        raise CheckError("missing manifest: %s" % path)
    with open(path, "rb") as handle:
        raw = handle.read()
    try:
        manifest = json.loads(raw)
    except ValueError as error:
        raise CheckError("invalid manifest %s: %s" % (path, error))
    if not isinstance(manifest, dict):
        raise CheckError("manifest %s is not an object" % path)
    if manifest.get("schema") != SCHEMA:
        raise CheckError("manifest %s schema is %r" % (path, manifest.get("schema")))
    if manifest.get("package") != PACKAGE:
        raise CheckError("manifest %s package is %r" % (path, manifest.get("package")))
    return raw, manifest


def verify_files(package, manifest, problems):
    stage = os.path.join(package, "stage")
    if not os.path.isdir(stage):
        problems.append("%s: missing stage directory" % package)
        return
    listed = {}
    files = manifest.get("files")
    if not isinstance(files, list) or not files:
        problems.append("%s: manifest has no files" % package)
        return
    for entry in files:
        path = entry.get("path", "")
        if not path or os.path.isabs(path) or ".." in path.split("/"):
            problems.append("%s: invalid staged path %r" % (package, path))
            continue
        if path in listed:
            problems.append("%s: duplicate staged path %s" % (package, path))
            continue
        listed[path] = entry
        target = os.path.join(stage, path)
        if not os.path.isfile(target):
            problems.append("%s: missing staged file %s" % (package, path))
            continue
        if sha256_file(target) != entry.get("sha256"):
            problems.append("%s: staged hash mismatch %s" % (package, path))
        try:
            expected_mode = normalise_mode(entry.get("mode"))
        except CheckError as error:
            problems.append("%s: %s" % (package, error))
            continue
        actual_mode = stat.S_IMODE(os.stat(target).st_mode)
        if actual_mode != expected_mode:
            problems.append(
                "%s: staged mode mismatch %s (%04o != %04o)"
                % (package, path, actual_mode, expected_mode)
            )
    for name in REQUIRED_FILES:
        if name not in listed:
            problems.append("%s: manifest does not stage %s" % (package, name))
    for base, _dirs, names in os.walk(stage):
        for name in names:
            relative = os.path.relpath(os.path.join(base, name), stage).replace(os.sep, "/")
            if relative not in listed:
                problems.append("%s: unlisted staged file %s" % (package, relative))


def verify_inputs(package, manifest, repo, donor, problems):
    if manifest.get("host_revision") != git(repo, "rev-parse", "HEAD").decode().strip():
        problems.append("%s: host revision is not the checked-out repository HEAD" % package)
    driver = manifest.get("driver")
    if not isinstance(driver, dict):
        problems.append("%s: manifest has no driver block" % package)
        return
    if driver.get("name") != "linux" or driver.get("path") != DRIVER_PATH:
        problems.append("%s: unexpected driver identity %r" % (package, driver))
    revision = driver.get("revision")
    if not isinstance(revision, str) or not re.fullmatch(r"[0-9a-f]{40}", revision):
        problems.append("%s: invalid driver revision %r" % (package, revision))
        return
    if git(donor, "rev-parse", "HEAD").decode().strip() != revision:
        problems.append("%s: donor checkout is not at the manifest revision" % package)
    locked = None
    lock = os.path.join(os.path.dirname(donor), "donors.lock")
    if os.path.isfile(lock):
        with open(lock, "r", encoding="utf-8") as handle:
            for line in handle:
                fields = line.split()
                if len(fields) >= 2 and fields[0] == "linux":
                    locked = fields[1]
                    break
    if locked != revision:
        problems.append("%s: manifest revision does not match donors.lock" % package)
    inputs = manifest.get("inputs")
    if not isinstance(inputs, list) or not inputs:
        problems.append("%s: manifest has no inputs" % package)
        return
    driver_hashes = {}
    for entry in inputs:
        path = entry.get("path", "")
        kind = entry.get("kind")
        digest = entry.get("sha256")
        if kind == "host":
            target = os.path.join(repo, path)
            if not os.path.isfile(target):
                problems.append("%s: missing host input %s" % (package, path))
                continue
            if sha256_file(target) != digest:
                problems.append("%s: host input hash mismatch %s" % (package, path))
            if entry.get("revision") != manifest.get("host_revision"):
                problems.append("%s: host input revision mismatch %s" % (package, path))
        elif kind in ("driver", "licence"):
            try:
                blob = donor_blob(donor, revision, path)
            except CheckError as error:
                problems.append("%s: %s" % (package, error))
                continue
            if sha256_bytes(blob) != digest:
                problems.append("%s: donor input hash mismatch %s" % (package, path))
            if kind == "driver":
                driver_hashes[os.path.basename(path)] = digest
        else:
            problems.append("%s: unknown input kind %r" % (package, kind))
    for entry in manifest.get("files", []):
        path = entry.get("path", "")
        if not path.startswith("share/linux-kpi/e1000/"):
            continue
        digest = driver_hashes.get(os.path.basename(path))
        if digest is None:
            problems.append("%s: staged driver source %s has no manifest input" % (package, path))
        elif entry.get("sha256") != digest:
            problems.append("%s: staged driver source differs from the donor %s" % (package, path))


def verify_usage(package, problems):
    launcher = os.path.join(package, "stage", "bin", "linux-kpi-host")
    if not os.path.isfile(launcher):
        problems.append("%s: missing linux-kpi-host launcher" % package)
        return
    try:
        completed = subprocess.run(
            [launcher, "--help"],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=10,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        problems.append("%s: usage self-test failed: %s" % (package, error))
        return
    output = completed.stdout.decode("utf-8", "replace")
    if completed.returncode != 0 or "usage:" not in output:
        problems.append(
            "%s: usage self-test exit %d output %r"
            % (package, completed.returncode, output.strip())
        )


def scan_base_tree(repo, problems):
    """Reject GPL driver source, objects and symbols outside the add-on tree."""
    tracked = tracked_files(repo)
    scanned = 0
    for path in tracked:
        if path.startswith("addons/"):
            continue
        name = os.path.basename(path)
        if re.fullmatch(r"e1000_.*\.(c|h|o|a)", name):
            problems.append("base tree tracks GPL driver source or object %s" % path)
        full = os.path.join(repo, path)
        if not is_elf(full):
            continue
        scanned += 1
        try:
            if driver_symbols(full):
                problems.append("base tree object %s contains a GPL driver symbol" % path)
        except CheckError as error:
            problems.append("%s: %s" % (path, error))
    return scanned


def verify_boundary(package, repo, problems):
    binary = os.path.join(package, "stage", "bin", "linux-kpi")
    if not os.path.isfile(binary):
        problems.append("%s: missing host binary" % package)
        return
    header = run(["readelf", "-h", binary])
    if header.returncode != 0:
        problems.append("%s: readelf -h failed for the host binary" % package)
    elif b"EXEC (Executable file)" not in header.stdout:
        problems.append("%s: host binary is not a separate executable" % package)
    dynamic = run(["readelf", "-d", binary])
    dynamic_text = dynamic.stdout.decode("utf-8", "replace")
    if "NEEDED" in dynamic_text:
        problems.append("%s: host binary has a dynamic dependency" % package)
    linked = run(["ldd", binary])
    linked_text = linked.stdout.decode("utf-8", "replace")
    if linked.returncode == 0 and "=>" in linked_text:
        problems.append("%s: host binary links shared libraries: %s" % (package, linked_text.strip()))
    elif linked.returncode not in (0, 1) or (
        linked.returncode == 1 and "not a dynamic executable" not in linked_text
    ):
        problems.append("%s: ldd failed: %s" % (package, linked_text.strip()))
    try:
        symbols = driver_symbols(binary)
        if "e1000_probe" not in symbols:
            problems.append("%s: host binary does not contain the driver probe" % package)
        print(
            "boundary: %s: ELF %s, ldd %r, %d e1000 symbols"
            % (
                package,
                "EXEC" if b"EXEC (Executable file)" in header.stdout else "not-EXEC",
                linked_text.strip(),
                len(symbols),
            )
        )
    except CheckError as error:
        problems.append("%s: %s" % (package, error))
    scanned = scan_base_tree(repo, problems)
    print("boundary: base tree %d tracked ELF objects scanned" % scanned)


def check_pair(a, b, repo, donor):
    problems = []
    raw_a, manifest_a = load_manifest(a)
    raw_b, manifest_b = load_manifest(b)
    if raw_a != raw_b:
        problems.append("manifests differ between the two clean builds")
    for package, manifest in ((a, manifest_a), (b, manifest_b)):
        verify_files(package, manifest, problems)
        verify_inputs(package, manifest, repo, donor, problems)
        verify_usage(package, problems)
        verify_boundary(package, repo, problems)
    print("host-build: checked %s and %s" % (a, b))
    return problems


def compile_fixture(directory):
    source = os.path.join(directory, "gpl_fixture.c")
    object_file = os.path.join(directory, "e1000_main.o")
    with open(source, "w", encoding="utf-8") as handle:
        handle.write("int e1000_probe(void) { return 0; }\n")
    completed = run(["clang", "-c", source, "-o", object_file])
    if completed.returncode != 0:
        raise CheckError(
            "cannot compile the GPL boundary fixture: %s"
            % completed.stdout.decode("utf-8", "replace").strip()
        )
    return object_file


def self_test():
    passed = True

    def expect(name, problems, wanted):
        nonlocal passed
        if bool(problems) != wanted:
            print("self-test: FAIL %s (%d problems: %s)" % (name, len(problems), problems))
            passed = False
        else:
            print("self-test: PASS %s" % name)

    with tempfile.TemporaryDirectory(prefix="host-build-check-") as temporary:
        fixture = compile_fixture(temporary)
        gpl_repo = os.path.join(temporary, "gpl-repo")
        os.mkdir(gpl_repo)
        git(gpl_repo, "init", "-q")
        shutil.copyfile(fixture, os.path.join(gpl_repo, "e1000_main.o"))
        git(gpl_repo, "add", "e1000_main.o")
        clean_repo = os.path.join(temporary, "clean-repo")
        os.mkdir(clean_repo)
        git(clean_repo, "init", "-q")

        package = os.path.join(temporary, "package")
        stage = os.path.join(package, "stage")
        os.makedirs(os.path.join(stage, "bin"))
        os.makedirs(os.path.join(stage, "licenses"))
        for name in ("NOTICE", "licenses/BSD-3-Clause.txt", "licenses/GPL-2.0"):
            with open(os.path.join(stage, name), "w", encoding="utf-8") as handle:
                handle.write("%s\n" % name)
        for name in ("bin/linux-kpi", "bin/linux-kpi-host"):
            with open(os.path.join(stage, name), "w", encoding="utf-8") as handle:
                handle.write("%s\n" % name)
            os.chmod(os.path.join(stage, name), 0o755)

        def manifest_for(stage_dir):
            files = []
            for base, _dirs, names in os.walk(stage_dir):
                for name in sorted(names):
                    full = os.path.join(base, name)
                    relative = os.path.relpath(full, stage_dir).replace(os.sep, "/")
                    files.append(
                        {
                            "path": relative,
                            "sha256": sha256_file(full),
                            "mode": "%03o" % stat.S_IMODE(os.stat(full).st_mode),
                        }
                    )
            return {
                "schema": SCHEMA,
                "package": PACKAGE,
                "host_revision": "0" * 40,
                "driver": {"name": "linux", "revision": "0" * 40, "path": DRIVER_PATH},
                "inputs": [],
                "files": sorted(files, key=lambda item: item["path"]),
            }

        manifest = manifest_for(stage)
        problems = []
        verify_files(package, manifest, problems)
        expect("package-files", problems, False)

        with open(os.path.join(stage, "bin", "linux-kpi"), "w", encoding="utf-8") as handle:
            handle.write("tampered\n")
        problems = []
        verify_files(package, manifest, problems)
        expect("staged-hash-mismatch", problems, True)
        with open(os.path.join(stage, "bin", "linux-kpi"), "w", encoding="utf-8") as handle:
            handle.write("bin/linux-kpi\n")
        os.chmod(os.path.join(stage, "bin", "linux-kpi"), 0o755)

        with open(os.path.join(stage, "extra"), "w", encoding="utf-8") as handle:
            handle.write("extra\n")
        problems = []
        verify_files(package, manifest, problems)
        expect("unlisted-staged-file", problems, True)
        os.unlink(os.path.join(stage, "extra"))

        problems = []
        scan_base_tree(clean_repo, problems)
        expect("clean-base-tree", problems, False)

        problems = []
        scan_base_tree(gpl_repo, problems)
        expect("base-tree-gpl-symbol", problems, True)

        launcher = os.path.join(stage, "bin", "linux-kpi-host")
        with open(launcher, "w", encoding="utf-8") as handle:
            handle.write("#!/bin/sh\necho 'usage: self-test'\n")
        os.chmod(launcher, 0o755)
        problems = []
        verify_usage(package, problems)
        expect("usage-self-test", problems, False)
        with open(launcher, "w", encoding="utf-8") as handle:
            handle.write("#!/bin/sh\nexit 2\n")
        os.chmod(launcher, 0o755)
        problems = []
        verify_usage(package, problems)
        expect("usage-self-test-regression", problems, True)
    return 0 if passed else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--a")
    parser.add_argument("--b")
    parser.add_argument("--repo", default=os.getcwd())
    parser.add_argument("--donor")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()

    if args.self_test:
        try:
            return self_test()
        except CheckError as error:
            print("host-build: %s" % error, file=sys.stderr)
            return 1
    if not args.a or not args.b:
        parser.error("--a and --b are required without --self-test")
    if not os.path.isdir(args.a):
        print("host-build: missing package %s" % args.a, file=sys.stderr)
        return 1
    if not os.path.isdir(args.b):
        print("host-build: missing package %s" % args.b, file=sys.stderr)
        return 1
    repo = os.path.abspath(args.repo)
    try:
        donor = os.path.abspath(args.donor) if args.donor else resolve_donor(repo)
        problems = check_pair(os.path.abspath(args.a), os.path.abspath(args.b), repo, donor)
    except CheckError as error:
        print("host-build: %s" % error, file=sys.stderr)
        return 1
    if problems:
        for problem in problems:
            print("host-build: FAIL %s" % problem)
        return 1
    print("host-build: PASS identical manifests, bound inputs, GPL boundary, usage self-test")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
