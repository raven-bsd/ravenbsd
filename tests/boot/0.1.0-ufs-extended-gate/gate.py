# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""K600-132 RC1 extended image cell gate.

One cell runs, on the exact extended image:

1. `payload`  - every staged package file is present in the raw UFS root with the
   exact bytes the package built;
2. `s786`     - the existing 0.1.0 UFS release gate (boot, UFS read-write mount,
   brush login, session, host SSH command, wrong-password refusal, clean
   poweroff, DR-72 budget on KVM), unmodified;
3. `trace`    - the K600-124 DTrace cell (finite syscall trace with entry,
   return and errno, read to completion, invalid-probe negative control);
4. `installed`- the K600-123 `--installed` smoke for the staged set, from the
   image's installed paths (never SSH-copied results).

The stage verdicts and every artifact path land in `cell-<arch>-<accel>-smpN.json`.
Exit 0 only when every stage passed; 77 when a required input (the smoke runner)
is absent; 2 on usage or setup.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import rc1_image  # noqa: E402

ARCH = "x86_64"
ROOT_IN_DISK_OFFSET = 34 * 512
PROFILE = "0.1.0-ufs-extended"
SUITE_DIR = "tests/packages/scripts"
SEED_SUITE = "seed"


class GateFailure(Exception):
    def __init__(self, stage: str, message: str, code: int = 1):
        super().__init__(message)
        self.stage = stage
        self.code = code


def log(message: str) -> None:
    print(f"rc1: {message}", flush=True)


def payload_files(root: Path, payload_root: Path, manifest: dict) -> list[tuple[str, Path, int]]:
    """Every staged file as (image path, source path, mode), trees plus injected."""
    staged: list[tuple[str, Path, int]] = []
    seen: set[str] = set()
    for tree in manifest.get("trees") or []:
        source = root / tree["src"]
        destination = tree["path"].rstrip("/")
        if not source.is_dir():
            raise GateFailure("payload", f"staged tree source {source} is missing")
        for path in sorted(source.rglob("*")):
            if not path.is_file() or path.is_symlink():
                continue
            relative = path.relative_to(source).as_posix()
            image_path = f"{destination}/{relative}"
            if image_path not in seen:
                seen.add(image_path)
                staged.append((image_path, path, path.stat().st_mode & 0o777))
    for image_path in manifest.get("injected") or []:
        source = payload_root / image_path.lstrip("/")
        if image_path not in seen:
            seen.add(image_path)
            staged.append((image_path, source, source.stat().st_mode & 0o777))
    if not staged:
        raise GateFailure("payload", "the manifest lists no staged package file")
    return staged


GROUP_SUITES = rc1_image.GROUP_SUITES


def installed_runs(staged: list[str], suites: dict[str, set[str]]) -> list[tuple[str, list[str]]]:
    """Place every staged package in the suite that carries its manifest row.

    A package prefers its group suite when that suite manifest exists; otherwise
    the seed suite covers it. A staged package with no row in any existing suite
    is a named failure: it must not be staged without a manifest, and it must not
    be silently dropped from the smoke.
    """
    runs: dict[str, list[str]] = {}
    unplaced: list[str] = []
    for name in sorted(staged):
        chosen = None
        for ticket, suite in GROUP_SUITES.items():
            if suite in suites and name in suites[suite]:
                chosen = suite
                break
        if chosen is None and SEED_SUITE in suites and name in suites[SEED_SUITE]:
            chosen = SEED_SUITE
        if chosen is None:
            unplaced.append(name)
            continue
        runs.setdefault(chosen, []).append(name)
    if unplaced:
        raise GateFailure(
            "installed",
            f"no existing smoke manifest covers the staged package(s) {unplaced}; "
            "the group suite or the seed suite must define a row for each",
        )
    order = {suite: index for index, suite in enumerate(list(GROUP_SUITES.values()) + [SEED_SUITE])}
    return sorted(runs.items(), key=lambda item: order.get(item[0], 99))


def suite_manifests(root: Path) -> dict[str, set[str]]:
    """Map every existing suite manifest to the package names it declares."""
    try:
        import tomli as toml_module
    except ModuleNotFoundError:  # pragma: no cover - Python 3.11+
        import tomllib as toml_module

    directory = root / "tests" / "packages" / "suites"
    if not directory.is_dir():
        raise GateFailure("installed", f"missing suite directory {directory}", 77)
    suites: dict[str, set[str]] = {}
    for path in sorted(directory.glob("*.toml")):
        document = toml_module.loads(path.read_text())
        suites[path.stem] = {row["name"] for row in document.get("package") or []}
    if not suites:
        raise GateFailure("installed", f"no suite manifest under {directory}", 77)
    return suites


def require_inputs(paths: list[Path], stage: str) -> None:
    for path in paths:
        if not path.exists():
            raise GateFailure(stage, f"missing required input {path}")


def run_stage(name: str, argv: list[str], root: Path, log_path: Path) -> None:
    log_path.parent.mkdir(parents=True, exist_ok=True)
    with log_path.open("wb") as handle:
        completed = subprocess.run(argv, cwd=root, stdout=handle, stderr=subprocess.STDOUT)
    if completed.returncode != 0:
        tail = log_path.read_text(errors="replace").splitlines()[-15:]
        raise GateFailure(
            name,
            f"exit {completed.returncode}: {' '.join(argv)}\n" + "\n".join(tail),
        )


def verify_payload(tool: Path, disk: Path, ufs_size: int,
                   staged: list[tuple[str, Path, int]]) -> None:
    for image_path, source, _mode in staged:
        argv = [
            str(tool), "--offset", str(ROOT_IN_DISK_OFFSET), "--size", str(ufs_size),
            str(disk), "cat", image_path,
        ]
        completed = subprocess.run(argv, capture_output=True)
        if completed.returncode != 0:
            raise GateFailure(
                "payload", f"cannot read {image_path} from the image: "
                f"{completed.stderr.decode(errors='replace').strip()}"
            )
        digest = hashlib.sha256(completed.stdout).hexdigest()
        expected = hashlib.sha256(source.read_bytes()).hexdigest()
        if digest != expected:
            raise GateFailure(
                "payload",
                f"{image_path} in the image is {digest}, the package built {expected}",
            )
    log(f"payload: {len(staged)} staged file(s) match their built bytes")


def suite_fixtures(root: Path, suite: str) -> list[Path]:
    """The suite's script fixtures, staged at `/_suite` for the installed smoke.

    `tests/packages/run.py` stages the suite scripts with the package payload in
    `stage` mode; its `--installed` mode skips staging entirely (`run.py`,
    `Runner.stage`, the first `if self.options.mode == "installed": return`), so
    the scripts would be missing at `/_suite/<script>`. The gate stages only the
    fixtures into a scratch copy of the root disk, never a package file, and
    re-verifies every package byte afterwards.
    """
    directory = root / "tests" / "packages" / "scripts" / suite
    if not directory.is_dir():
        raise GateFailure("installed", f"suite `{suite}` has no script directory {directory}")
    scripts = sorted(path for path in directory.iterdir() if path.is_file())
    if not scripts:
        raise GateFailure("installed", f"suite `{suite}` has no script fixture in {directory}")
    return scripts


def stage_fixtures(tool: Path, disk: Path, ufs_size: int, scripts: list[Path],
                   copy: Path) -> None:
    if copy.exists():
        copy.unlink()
    shutil.copyfile(disk, copy)
    for script in scripts:
        argv = [
            str(tool), "--offset", str(ROOT_IN_DISK_OFFSET), "--size", str(ufs_size),
            str(copy), "put", str(script), f"/_suite/{script.name}",
            "--mode", "755", "--parents",
        ]
        completed = subprocess.run(argv, capture_output=True)
        if completed.returncode != 0:
            raise GateFailure(
                "installed",
                f"cannot stage fixture {script.name}: "
                f"{completed.stderr.decode(errors='replace').strip()}",
            )
    completed = subprocess.run(
        [str(tool), "--offset", str(ROOT_IN_DISK_OFFSET), "--size", str(ufs_size),
         str(copy), "check"],
        capture_output=True,
    )
    if completed.returncode != 0:
        raise GateFailure(
            "installed",
            f"the fixture staging left the UFS root unclean: "
            f"{completed.stderr.decode(errors='replace').strip()}",
        )


def read_manifest(path: Path) -> dict:
    return json.loads(path.read_text())


def installed_selection(root: Path, staged: list[str]) -> list[tuple[str, list[str]]]:
    runner = root / "tests" / "packages" / "run.py"
    try:
        require_inputs([runner], "installed")
    except GateFailure as failure:
        raise GateFailure(
            "installed",
            f"{failure} (K600-123 supplies the installed smoke runner; it is not merged "
            "into this candidate yet)",
            77,
        ) from None
    try:
        suites = suite_manifests(root)
    except GateFailure as failure:
        raise GateFailure("installed", str(failure), 77) from None
    return installed_runs(staged, suites)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="0.1.0-ufs-extended-gate")
    parser.add_argument("--accel", required=True, choices=("kvm", "tcg"))
    parser.add_argument("--smp", required=True, type=int)
    parser.add_argument("--arch", default=ARCH, choices=(ARCH,))
    parser.add_argument("--esp", required=True)
    parser.add_argument("--disk", required=True)
    parser.add_argument("--root", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--manifest", default=None)
    parser.add_argument("--payload", default=None)
    parser.add_argument("--total-timeout", type=int, default=300)
    parser.add_argument("--ssh-timeout", type=int, default=240)
    args = parser.parse_args(argv)

    root = Path(args.root).resolve()
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    manifest_path = Path(args.manifest) if args.manifest else root / "build/rc1/manifest.json"
    payload_root = Path(args.payload) if args.payload else root / "build/rc1/payload"
    disk = Path(args.disk).resolve()
    esp = Path(args.esp).resolve()
    suffix = f"{args.arch}-{args.accel}-smp{args.smp}"
    cell = {
        "ticket": "K600-132",
        "cell": suffix,
        "accel": args.accel,
        "smp": args.smp,
        "image": {"esp": str(esp), "disk": str(disk)},
        "stages": {},
    }
    try:
        require_inputs([manifest_path, payload_root, disk, esp], "setup")
        manifest = read_manifest(manifest_path)
        cell["ufs_size"] = manifest.get("ufs_size")
        cell["green"] = [row["name"] for row in manifest.get("green") or []]
        staged = payload_files(root, payload_root, manifest)
        cell["staged_files"] = len(staged)

        tool = root / "target" / "debug" / "ufs-inject"
        require_inputs([tool], "payload")
        verify_payload(tool, disk, manifest["ufs_size"], staged)
        cell["stages"]["payload"] = {"status": "pass", "files": len(staged)}

        # Boot a private copy of the ESP: another lane may be qualifying the same
        # built image at the same time, and QEMU takes a write lock on the file.
        private_esp = out / f"esp-{suffix}.img"
        if not private_esp.exists():
            shutil.copyfile(esp, private_esp)
        esp = private_esp

        s786_log = out / f"s786-{suffix}.log"
        run_stage(
            "s786",
            [sys.executable, str(root / "tests/boot/0.1.0-ufs-gate/gate.py"),
             "--arch", args.arch, "--accel", args.accel, "--smp", str(args.smp),
             "--esp", str(esp), "--disk", str(disk), "--root", str(root),
             "--out", str(out), "--total-timeout", str(args.total_timeout),
             "--ssh-timeout", str(args.ssh_timeout)],
            root, s786_log,
        )
        cell["stages"]["s786"] = {
            "status": "pass",
            "manifest": str(out / f"manifest-{suffix}.json"),
            "log": str(s786_log),
        }

        trace_log = out / f"trace-{suffix}.log"
        run_stage(
            "trace",
            [sys.executable, str(root / "tests/dtrace/trace_gate.py"),
             "--arch", args.arch, "--accel", args.accel, "--smp", str(args.smp),
             "--esp", str(esp), "--disk", str(disk), "--out", str(out),
             "--s786-manifest", str(out / f"manifest-{suffix}.json")],
            root, trace_log,
        )
        cell["stages"]["trace"] = {"status": "pass", "log": str(trace_log)}

        failures: list[str] = []
        installed_rows: list[dict] = []
        if args.accel == "kvm":
            runs = installed_selection(root, cell["green"])
        else:
            # The K600-123 runner is specified for KVM `-smp 2` (K600-123 R01) and
            # its per-boot SSH readiness window does not cover a TCG boot; the
            # installed smoke is therefore a KVM row (both KVM cells run it) and a
            # TCG cell proves the payload and the same S786/DTrace functional stages.
            runs = []
            cell["stages"]["installed"] = {
                "status": "skipped",
                "reason": "the installed package smoke runs on the KVM cells; the "
                          "TCG cell proves the payload and the S786/DTrace stages",
            }
        for suite, packages in runs:
            suite_out = out / f"installed-{suite}"
            scripts = suite_fixtures(root, suite)
            scratch = out / f"installed-root-{suite}-{suffix}.img"
            stage_fixtures(tool, disk, manifest["ufs_size"], scripts, scratch)
            verify_payload(tool, scratch, manifest["ufs_size"], staged)
            argv = [sys.executable, str(root / "tests/packages/run.py"),
                    "--installed", "--suite", suite, "--accel", args.accel,
                    "--smp", str(args.smp), "--esp", str(esp),
                    "--disk", str(scratch), "--out", str(suite_out)]
            for name in packages:
                argv.extend(["--package", name])
            log_path = out / f"installed-{suite}.log"
            try:
                run_stage("installed", argv, root, log_path)
            except GateFailure as failure:
                failures.append(f"{suite}: {failure}")
            results_path = suite_out / "results.json"
            rows = []
            if results_path.is_file():
                results = read_manifest(results_path)
                rows = [
                    (row.get("name"), test.get("name"), test.get("status"))
                    for row in results.get("packages") or []
                    for test in row.get("tests") or []
                ]
                red = [row for row in rows if row[2] != "pass"]
                if red:
                    failures.append(f"{suite}: red rows {red}")
            installed_rows.append(
                {"suite": suite, "packages": packages, "rows": rows,
                 "fixtures": [path.name for path in scripts],
                 "disk": str(scratch),
                 "log": str(log_path), "results": str(results_path)}
            )
        if failures:
            raise GateFailure("installed", "\n".join(failures))
        if runs:
            cell["stages"]["installed"] = {"status": "pass", "suites": installed_rows}
    except GateFailure as failure:
        cell["stages"][failure.stage] = {"status": "fail", "detail": str(failure)}
        cell["result"] = "fail"
        (out / f"cell-{suffix}.json").write_text(json.dumps(cell, indent=2) + "\n")
        log(f"FAIL stage={failure.stage} {failure}")
        return failure.code

    cell["result"] = "pass"
    (out / f"cell-{suffix}.json").write_text(json.dumps(cell, indent=2) + "\n")
    log(f"PASS cell={suffix} staged={cell['staged_files']} "
        f"green={len(cell['green'])}")
    log(f"manifest {out / f'cell-{suffix}.json'}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
