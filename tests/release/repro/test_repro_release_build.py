# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Tests for scripts/repro-release-build.sh.

The checker is exercised end to end against a small fixture repository: its `image` goal writes
the four release artifacts deterministically, so the clean-clone prepare/build/compare flow and
its three required outcomes (match passes, wrong image hash fails, stale add-on binary fails) run
without a real product build.
"""

from __future__ import annotations

import shutil
import subprocess
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[3]
SCRIPT = REPO_ROOT / "scripts" / "repro-release-build.sh"

MAKEFILE = """\
image:
\tmkdir -p build/$(ARCH)
\tprintf 'kernel %s %s\\n' "$$(git rev-parse HEAD)" "$$SOURCE_DATE_EPOCH" > build/$(ARCH)/kernel.elf
\tprintf 'loader %s %s\\n' "$$(git rev-parse HEAD)" "$$SOURCE_DATE_EPOCH" > build/$(ARCH)/loader.efi
\tprintf 'initfs %s %s\\n' "$$(git rev-parse HEAD)" "$$SOURCE_DATE_EPOCH" > build/$(ARCH)/initfs.img
\tprintf 'image %s %s\\n' "$$(git rev-parse HEAD)" "$$SOURCE_DATE_EPOCH" > build/$(ARCH)/ravenbsd-$(ARCH).img
"""

SSH_PROFILE = """\
[[files]]
src = "build/ssh/{arch}/bin/sshd"
path = "/usr/sbin/sshd"
generated = true
"""

SSH_BUILD = """\
#!/bin/sh
cd "$(dirname "$0")/../.."
arch=x86_64
while [ $# -gt 0 ]; do
    case "$1" in
        --arch) arch=$2; shift 2 ;;
        *) shift ;;
    esac
done
mkdir -p "build/ssh/$arch/bin"
printf 'sshd %s\\n' "$(git rev-parse HEAD)" > "build/ssh/$arch/bin/sshd"
"""


def git(repo: Path, *args: str) -> None:
    subprocess.run(
        ["git", "-C", str(repo), *args],
        check=True,
        capture_output=True,
    )


def make_repo(tmp_path: Path, with_addon: bool = False) -> Path:
    repo = tmp_path / "fixture"
    repo.mkdir()
    git(repo, "init", "-q")
    (repo / "profiles").mkdir()
    (repo / "profiles" / "release.toml").write_text('name = "release"\n')
    (repo / "profiles" / "release.d").mkdir()
    (repo / "profiles" / "release.d" / "10-base.toml").write_text('[[files]]\nsrc = "etc/base"\npath = "/etc/base"\n')
    if with_addon:
        (repo / "profiles" / "release.d" / "85-ssh.toml").write_text(SSH_PROFILE)
        (repo / "addons" / "ssh").mkdir(parents=True)
        build = repo / "addons" / "ssh" / "build.sh"
        build.write_text(SSH_BUILD)
        build.chmod(0o755)
    (repo / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.89.0"\n')
    (repo / "Makefile").write_text(MAKEFILE)
    git(repo, "add", "-A")
    git(
        repo,
        "-c",
        "user.name=S865 Test",
        "-c",
        "user.email=s865@example.invalid",
        "commit",
        "-q",
        "-m",
        "fixture",
    )
    return repo


def run(work: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["sh", str(SCRIPT), *args, "--work", str(work)],
        capture_output=True,
        text=True,
    )


def prepare_and_build(repo: Path, work: Path) -> subprocess.CompletedProcess[str]:
    prepared = run(work, "--prepare", "--repo", str(repo), "--ref", "HEAD")
    assert prepared.returncode == 0, prepared.stderr + prepared.stdout
    built = run(work, "--build")
    assert built.returncode == 0, built.stderr + built.stdout
    return built


def test_matching_clean_build_passes(tmp_path: Path) -> None:
    repo = make_repo(tmp_path)
    first = tmp_path / "first"
    second = tmp_path / "second"
    prepare_and_build(repo, first)
    prepare_and_build(repo, second)

    compared = run(second, "--compare", str(first / "out"))
    assert compared.returncode == 0, compared.stderr + compared.stdout
    assert "repro-release-build: PASS" in compared.stdout
    for name in ("kernel.elf", "loader.efi", "initfs.img", "ravenbsd-x86_64.img"):
        assert f"match build/x86_64/{name}" in compared.stdout


def test_mismatched_image_hash_fails(tmp_path: Path) -> None:
    repo = make_repo(tmp_path)
    accepted = tmp_path / "accepted"
    prepare_and_build(repo, accepted)
    manifest = accepted / "out" / "manifest.txt"
    lines = manifest.read_text().splitlines()
    manifest.write_text(
        "\n".join(
            "0" * 64 + "  build/x86_64/ravenbsd-x86_64.img" if line.endswith("ravenbsd-x86_64.img") else line
            for line in lines
        )
        + "\n"
    )

    built = tmp_path / "built"
    prepare_and_build(repo, built)
    compared = run(built, "--compare", str(accepted / "out"))
    assert compared.returncode == 1
    assert "FAIL build/x86_64/ravenbsd-x86_64.img" in compared.stderr
    assert "expected=" + "0" * 64 in compared.stderr


def test_accepted_candidate_missing_artifact_fails(tmp_path: Path) -> None:
    repo = make_repo(tmp_path)
    accepted = tmp_path / "accepted"
    prepare_and_build(repo, accepted)
    manifest = accepted / "out" / "manifest.txt"
    manifest.write_text(
        "".join(line for line in manifest.read_text().splitlines(keepends=True) if "kernel.elf" not in line)
    )

    built = tmp_path / "built"
    prepare_and_build(repo, built)
    compared = run(built, "--compare", str(accepted / "out"))
    assert compared.returncode == 1
    assert "accepted candidate has no build/x86_64/kernel.elf" in compared.stderr


def test_accepted_candidate_commit_mismatch_fails(tmp_path: Path) -> None:
    repo = make_repo(tmp_path)
    accepted = tmp_path / "accepted"
    prepare_and_build(repo, accepted)
    meta = accepted / "out" / "meta.txt"
    meta.write_text(meta.read_text().replace("commit=", "commit=deadbeef", 1))

    built = tmp_path / "built"
    prepare_and_build(repo, built)
    compared = run(built, "--compare", str(accepted / "out"))
    assert compared.returncode == 1
    assert "accepted candidate commit deadbeef" in compared.stderr


def test_stale_addon_binary_fails_before_build(tmp_path: Path) -> None:
    repo = make_repo(tmp_path, with_addon=True)
    work = tmp_path / "stale"
    prepared = run(work, "--prepare", "--repo", str(repo), "--ref", "HEAD")
    assert prepared.returncode == 0, prepared.stderr + prepared.stdout

    staged = work / "clone" / "build" / "ssh" / "x86_64" / "bin" / "sshd"
    staged.parent.mkdir(parents=True)
    staged.write_text("stale prebuilt addon\n")

    built = run(work, "--build")
    assert built.returncode == 2
    assert "stale add-on risk" in built.stderr
    assert not (work / "out" / "manifest.txt").exists()


def test_addon_is_rebuilt_from_source_and_recorded(tmp_path: Path) -> None:
    repo = make_repo(tmp_path, with_addon=True)
    work = tmp_path / "addon"
    prepare_and_build(repo, work)

    binary = work / "clone" / "build" / "ssh" / "x86_64" / "bin" / "sshd"
    assert binary.is_file()
    assert binary.read_text().startswith("sshd ")
    recorded = (work / "out" / "addons-after.txt").read_text()
    assert "build/ssh/x86_64/bin/sshd" in recorded
    assert (work / "logs" / "addon-ssh.log").is_file()


def test_build_without_prepare_is_rejected(tmp_path: Path) -> None:
    work = tmp_path / "empty"
    built = run(work, "--build")
    assert built.returncode == 2
    assert "run --prepare first" in built.stderr


def test_work_tree_outside_tmp_is_rejected() -> None:
    if not shutil.which("sh"):
        return
    outside = REPO_ROOT / "build" / "s865-should-not-exist"
    result = subprocess.run(
        ["sh", str(SCRIPT), "--prepare", "--work", str(outside)],
        capture_output=True,
        text=True,
    )
    assert result.returncode == 2
    assert "work directory must be under /tmp" in result.stderr
    assert not outside.exists()
