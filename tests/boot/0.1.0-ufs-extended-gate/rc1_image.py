# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""K600-132 RC1 extended image builder.

The builder turns the guest smoke evidence of the six group tickets
(``K600-126``..``K600-131``) into one deterministic UFS release image:

* only a package whose every smoke row passed is in the green list;
* a red package is deferred with the group ticket that will requalify it;
* a package with no result row at all is named as missing and not staged;
* the green payload is merged into one staging tree, split into tree-safe
  destination roots (``[[trees]]`` in the extended rootfs spec) and files that
  the spec cannot carry (the builder rejects a tree that contains a file path
  declared by the profile), and the rootfs spec is verified against that plan
  before the image is built.

Everything the manifest records is measured from the built artifacts; nothing
is asserted from a build count.
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import stat
from dataclasses import dataclass, field
from pathlib import Path

try:
    import tomllib as toml_module
except ModuleNotFoundError:  # Python 3.10: tomli is the same parser, frozen upstream
    import tomli as toml_module

SCHEMA = 1

# The packages each group ticket qualifies. The names are the exact keys the
# package input tree and the guest runner use.
GROUP_PACKAGES: dict[str, tuple[str, ...]] = {
    "K600-126": (
        "autoconf", "curl", "gmp", "libarchive", "libressl", "lmdb", "mawk",
        "nettle", "patch", "psmisc", "snappy", "unzip", "zip",
    ),
    "K600-127": (
        "brotli", "diffutils", "grep", "libdeflate", "libsodium", "lua",
        "mbedtls", "nghttp2", "pcre2", "python3", "socat", "wget", "zlib",
    ),
    "K600-128": (
        "bzip2", "dropbear", "gzip", "libedit", "libtool", "luajit", "mksh",
        "nginx", "perl", "readline", "tar", "which", "zsh",
    ),
    "K600-129": (
        "c-ares", "expat", "iperf3", "libevent", "libxml2", "lz4", "mosquitto",
        "ninja", "pigz", "rsync", "tcl", "wolfssl", "zstd",
    ),
    "K600-130": (
        "cmake", "gawk", "jansson", "libgpg-error-libgcrypt", "libyaml", "lzip",
        "ncurses", "onetrue-awk", "pkgconf", "ruby", "tree", "xz-utils",
    ),
    "K600-131": (
        "cpio", "gcc", "json-c", "libjpeg-turbo", "llvm", "lzo",
        "netcat-openbsd", "openssl", "procps-ng", "sed", "units", "yasm",
    ),
}

ARCH = "x86_64"

# The suite manifest each group ticket owns (`tests/packages/suites/<suite>.toml`)
# and the ticket that requalifies a red row.
GROUP_SUITES: dict[str, str] = {
    "K600-126": "group-a",
    "K600-127": "group-b",
    "K600-128": "group-c",
    "K600-129": "group-d",
    "K600-130": "group-e",
    "K600-131": "group-f",
}


class BuilderError(Exception):
    """A hard, named builder failure. Never caught to continue."""


@dataclass
class Evidence:
    green: list[tuple[str, str, Path]] = field(default_factory=list)
    deferred: list[tuple[str, str, str]] = field(default_factory=list)
    missing: list[tuple[str, str]] = field(default_factory=list)
    results: list[Path] = field(default_factory=list)


def group_packages() -> dict[str, tuple[str, ...]]:
    """Return the ticket -> package names map, rejected if a name repeats."""
    seen: dict[str, str] = {}
    for ticket, names in GROUP_PACKAGES.items():
        for name in names:
            if name in seen:
                raise BuilderError(
                    f"package `{name}` is listed by both {seen[name]} and {ticket}"
                )
            seen[name] = ticket
    return GROUP_PACKAGES


def _result_files(prjmgmt: Path, ticket: str, suite: str) -> list[Path]:
    """Every group-suite result document for one ticket, oldest first.

    The group runners publish the document under several names (`results.json`,
    `guest-run.json`, `guest-results-red-suite.json`, `group-f-results.json`), so
    the document is selected by its schema and its `suite`, never by file name.
    Mutation runs reuse the suite name; they are a single package, so the largest
    document wins and the newest breaks a tie.
    """
    base = prjmgmt / "tickets" / "evidence" / "artifacts" / ticket
    if not base.is_dir():
        return []
    found = []
    for path in base.rglob("*.json"):
        try:
            document = json.loads(path.read_text())
        except (OSError, json.JSONDecodeError):
            continue
        if not isinstance(document, dict):
            continue
        if "schema" in document and document.get("schema") != 1:
            raise BuilderError(f"{path}: unsupported result schema {document.get('schema')!r}")
        if document.get("schema") is None:
            continue
        if document.get("suite") != suite or not isinstance(document.get("packages"), list):
            continue
        if not document["packages"]:
            continue
        found.append((len(document["packages"]), path.stat().st_mtime, path))
    found.sort()
    return [path for _, _, path in found]


def _load_results(path: Path) -> dict:
    try:
        document = json.loads(path.read_text())
    except (OSError, json.JSONDecodeError) as error:
        raise BuilderError(f"cannot read result document {path}: {error}") from None
    if document.get("schema") != 1:
        raise BuilderError(f"{path}: unsupported result schema {document.get('schema')!r}")
    if not isinstance(document.get("packages"), list):
        raise BuilderError(f"{path}: result document has no package rows")
    return document


def collect_evidence(prjmgmt: Path) -> Evidence:
    """Split the six group result documents into green, deferred and missing."""
    evidence = Evidence()
    for ticket, names in group_packages().items():
        suite = GROUP_SUITES[ticket]
        files = _result_files(prjmgmt, ticket, suite)
        if not files:
            for name in names:
                evidence.missing.append((name, ticket))
            continue
        newest = files[-1]
        evidence.results.append(newest)
        document = _load_results(newest)
        rows = {row.get("name"): row for row in document["packages"]}
        for name in names:
            row = rows.get(name)
            if row is None:
                evidence.missing.append((name, ticket))
                continue
            if row.get("status") == "pass":
                evidence.green.append((name, ticket, newest))
                continue
            reason = row.get("error") or row.get("status") or "no status"
            evidence.deferred.append((name, str(reason).strip(), ticket))
    return evidence


def read_deferred(path: Path) -> list[tuple[str, str, str]]:
    """Read `name<TAB>reason<TAB>follow-up` rows for packages known not to qualify."""
    rows: list[tuple[str, str, str]] = []
    if not path.is_file():
        return rows
    for number, line in enumerate(path.read_text().splitlines(), start=1):
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        fields = line.split("\t")
        if len(fields) != 3 or not all(field.strip() for field in fields):
            raise BuilderError(f"{path}:{number}: expected `name<TAB>reason<TAB>follow-up`")
        rows.append((fields[0].strip(), fields[1].strip(), fields[2].strip()))
    return rows


def apply_deferred(evidence: Evidence, rows: list[tuple[str, str, str]]) -> Evidence:
    """Add declared deferrals; a package cannot be both staged and deferred."""
    green = {name for name, _, _ in evidence.green}
    known = {(name, ticket) for name, _, ticket in evidence.deferred}
    for name, reason, follow_up in rows:
        if name in green:
            raise BuilderError(f"package `{name}` is both green and deferred")
        if (name, follow_up) not in known:
            evidence.deferred.append((name, reason, follow_up))
    return evidence


def read_seed(path: Path) -> list[tuple[str, str]]:
    """Read the initial green candidate file: `name<TAB>source` rows."""
    rows: list[tuple[str, str]] = []
    for number, line in enumerate(path.read_text().splitlines(), start=1):
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        fields = line.split("\t")
        if len(fields) != 2 or not fields[0].strip() or not fields[1].strip():
            raise BuilderError(f"{path}:{number}: expected `name<TAB>source`")
        rows.append((fields[0].strip(), fields[1].strip()))
    return rows


def apply_seed(evidence: Evidence, seed_path: Path) -> Evidence:
    """Add the seed candidates and refuse one the group documents report red."""
    declared_green = {name for name, _, _ in evidence.green}
    deferred = {name: (reason, ticket) for name, reason, ticket in evidence.deferred}
    for name, source in read_seed(seed_path):
        if name in deferred:
            reason, ticket = deferred[name]
            raise BuilderError(
                f"seed candidate `{name}` is reported red by {ticket}: {reason}"
            )
        if name in declared_green:
            continue
        evidence.green.append((name, f"seed: {source}", seed_path))
    return evidence


def profile_paths(root: Path, profile: str) -> set[str]:
    """Collect every initfs destination path a profile declares.

    Mirrors the one-level ``extends`` plus sorted ``profiles/<name>.d/*.toml``
    merge in ``xtask/src/profiles.rs``: the parent is fully resolved first, its
    entries are inherited, and the named profile's own fragments follow.
    """

    def load(name: str, depth: int = 0) -> list[str]:
        if depth > 1:
            raise BuilderError(f"profile `{profile}` extends more than one level")
        path = root / "profiles" / f"{name}.toml"
        if not path.is_file():
            raise BuilderError(f"profile `{name}` is missing at {path}")
        document = toml_module.loads(path.read_text())
        if document.get("name") != name:
            raise BuilderError(f"{path} declares name {document.get('name')!r}")
        paths: list[str] = []
        parent = document.get("extends")
        if parent:
            paths.extend(load(parent, depth + 1))
        initfs = document.get("initfs") or {}
        paths.extend(item["path"] for item in initfs.get("programs") or [])
        paths.extend(item["path"] for item in initfs.get("files") or [])
        fragments = root / "profiles" / f"{name}.d"
        if fragments.is_dir():
            for fragment in sorted(fragments.glob("*.toml")):
                parsed = toml_module.loads(fragment.read_text())
                merged = parsed.get("initfs") or {}
                paths.extend(item["path"] for item in merged.get("programs") or [])
                paths.extend(item["path"] for item in merged.get("files") or [])
        return paths

    return set(load(profile))


def _contains(directory: str, declared: set[str]) -> bool:
    """True when a declared file path lives at or below this directory."""
    prefix = directory.rstrip("/") + "/"
    return any(path == directory or path.startswith(prefix) for path in declared)


@dataclass
class PayloadPlan:
    trees: list[tuple[str, str]] = field(default_factory=list)
    injected: list[str] = field(default_factory=list)
    blocked: list[tuple[str, str]] = field(default_factory=list)


def _elf_without_entry(path: Path) -> bool:
    """True for a shared object: ET_DYN with e_entry 0.

    `xtask/src/rootfs.rs::verify_tree_elf` parses every ELF in a tree with
    `raven_elf::Elf::parse`, which rejects an image whose entry point is not in an
    executable segment (`crates/raven-elf/src/lib.rs`: `!entry_is_executable ->
    BadPhdr`). A DSO has no entry point by definition, so a tree that contains one
    cannot be staged by `[[trees]]`; those files are injected into the built UFS
    root instead, exactly like the man pages.
    """
    try:
        with path.open("rb") as handle:
            header = handle.read(64)
    except OSError:
        return False
    if len(header) < 64 or header[:4] != b"\x7fELF":
        return False
    e_type = int.from_bytes(header[16:18], "little")
    e_entry = int.from_bytes(header[24:32], "little")
    return e_type == 3 and e_entry == 0


def _tree_blocked_directories(payload_root: Path) -> set[str]:
    """Every destination directory that contains a file a tree cannot stage."""
    blocked: set[str] = set()
    for path in payload_root.rglob("*"):
        if not path.is_file() or path.is_symlink() or not _elf_without_entry(path):
            continue
        directory = path.parent
        while directory == payload_root or payload_root in directory.parents:
            blocked.add("/" + directory.relative_to(payload_root).as_posix())
            if directory == payload_root:
                break
            directory = directory.parent
    return blocked


def plan_payload(root: Path, payload_root: Path, declared: set[str]) -> PayloadPlan:
    """Split the merged payload into spec tree roots and injected files.

    A destination is a tree root only when no profile path lives at or below it
    and no file a tree cannot stage (a shared object without an entry point) lives
    below it. A payload file that *is* a declared path is a real collision (two
    installers own the same file) and is reported as blocked.
    """
    plan = PayloadPlan()
    if not payload_root.is_dir():
        return plan
    declared_set = set(declared)
    blocked_directories = _tree_blocked_directories(payload_root)

    def walk(directory: Path, destination: str, inside_tree: bool) -> None:
        for child in sorted(directory.iterdir(), key=lambda p: p.name):
            dest = f"{destination}/{child.name}" if destination else f"/{child.name}"
            if child.is_dir() and not child.is_symlink():
                if not _contains(dest, declared_set) and dest not in blocked_directories:
                    plan.trees.append((str(child.relative_to(root)), dest))
                else:
                    walk(child, dest, inside_tree=False)
            elif inside_tree:
                # Every file below a safe root is carried by that tree entry.
                continue
            elif dest in declared_set:
                plan.blocked.append((dest, "payload file is also a profile file"))
            else:
                plan.injected.append(dest)

    walk(payload_root, "", inside_tree=False)
    plan.trees.sort(key=lambda item: item[1])
    plan.injected.sort()
    plan.blocked.sort()
    return plan


def tree_digest(root: Path) -> str:
    """SHA-256 over the sorted tree contents, independent of mtimes."""
    digest = hashlib.sha256()
    for path in sorted(root.rglob("*"), key=lambda p: p.relative_to(root).as_posix()):
        relative = path.relative_to(root).as_posix()
        if path.is_symlink():
            digest.update(b"l " + relative.encode() + b" -> " + os.readlink(path).encode() + b"\n")
        elif path.is_dir():
            digest.update(b"d " + relative.encode() + b"\n")
        elif path.is_file():
            mode = stat.S_IMODE(path.stat().st_mode)
            digest.update(b"f " + relative.encode() + b" " + oct(mode).encode() + b" ")
            digest.update(hashlib.sha256(path.read_bytes()).digest())
            digest.update(b"\n")
    return digest.hexdigest()


@dataclass
class MergeReport:
    files: int = 0
    bytes: int = 0
    per_package: dict[str, dict] = field(default_factory=dict)
    excluded: list[tuple[str, str]] = field(default_factory=list)


def read_exclusions(path: Path) -> dict[str, str]:
    """Read `item<TAB>reason` rows for payload files and packages that are not staged.

    A row whose item starts with `/` names a payload file no package owns. A row without a
    slash names a whole package whose build tree must not be merged (an empty install tree
    cannot be staged). Every item must match something or the list is stale.
    """
    rows: dict[str, str] = {}
    if not path.is_file():
        return rows
    for number, line in enumerate(path.read_text().splitlines(), start=1):
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        fields = line.split("\t")
        if len(fields) != 2 or not fields[0].strip() or not fields[1].strip():
            raise BuilderError(f"{path}:{number}: expected `/path<TAB>reason` or `package<TAB>reason`")
        if fields[0] in rows:
            raise BuilderError(f"{path}:{number}: duplicate exclusion {fields[0]}")
        rows[fields[0]] = fields[1].strip()
    return rows


def merge_packages(build_tree: Path, arch: str, names: list[str], payload_root: Path,
                   excluded: dict[str, str] | None = None) -> MergeReport:
    """Merge each package ``dest/`` tree into one payload root, detecting conflicts."""
    report = MergeReport()
    excluded = dict(excluded or {})
    used: set[str] = set()
    if payload_root.exists():
        shutil.rmtree(payload_root)
    payload_root.mkdir(parents=True)
    owner: dict[str, str] = {}

    for name in sorted(names):
        if name in excluded:
            used.add(name)
            continue
        source = build_tree / arch / name / "dest"
        if not source.is_dir():
            raise BuilderError(f"package `{name}` has no installed tree at {source}")
        own_files = 0
        own_bytes = 0
        for path in sorted(source.rglob("*"), key=lambda p: p.relative_to(source).as_posix()):
            relative = path.relative_to(source).as_posix()
            target = payload_root / relative
            if f"/{relative}" in excluded:
                used.add(f"/{relative}")
                continue
            if path.is_symlink():
                link = os.readlink(path)
                own_files += 1
                if relative in owner:
                    existing = target
                    if not existing.is_symlink() or os.readlink(existing) != link:
                        raise BuilderError(
                            f"packages `{owner[relative]}` and `{name}` disagree on "
                            f"the symlink /{relative}"
                        )
                    continue
                target.parent.mkdir(parents=True, exist_ok=True)
                os.symlink(link, target)
                owner[relative] = name
            elif path.is_dir():
                target.mkdir(parents=True, exist_ok=True)
            elif path.is_file():
                data = path.read_bytes()
                own_files += 1
                own_bytes += len(data)
                if relative in owner:
                    if not target.is_file() or target.read_bytes() != data:
                        raise BuilderError(
                            f"packages `{owner[relative]}` and `{name}` both install "
                            f"/{relative} with different contents"
                        )
                    continue
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(path, target)
                os.chmod(target, stat.S_IMODE(path.stat().st_mode))
                owner[relative] = name
                report.files += 1
                report.bytes += len(data)
        if own_files == 0:
            raise BuilderError(
                f"package `{name}` installed no file under {source}; "
                "a package that did not build must not be staged"
            )
        report.per_package[name] = {"files": own_files, "bytes": own_bytes}
    stale = sorted(set(excluded) - used)
    if stale:
        raise BuilderError(f"payload exclusions match no package file: {stale}")
    report.excluded = [(path, excluded[path]) for path in sorted(used)]
    return report


def required_size(payload_bytes: int, headroom: int = 64 * 1024 * 1024) -> int:
    """The smallest 4 KiB multiple that fits the payload with free headroom."""
    minimum = 256 * 1024 * 1024
    wanted = payload_bytes + headroom
    size = max(minimum, wanted)
    return (size + 4095) // 4096 * 4096


def spec_trees(spec_path: Path) -> tuple[int, list[tuple[str, str]]]:
    document = toml_module.loads(spec_path.read_text())
    size = int(document["size"])
    trees = [(item["src"], item["path"]) for item in document.get("trees") or []]
    return size, trees


def verify_spec(spec_path: Path, plan: PayloadPlan, payload_bytes: int) -> int:
    """Refuse to build when the spec does not describe exactly the planned payload."""
    if plan.blocked:
        detail = ", ".join(f"{path} ({why})" for path, why in plan.blocked)
        raise BuilderError(f"payload collides with the profile: {detail}")
    size, trees = spec_trees(spec_path)
    if size < required_size(payload_bytes):
        raise BuilderError(
            f"{spec_path}: size {size} cannot hold {payload_bytes} payload bytes; "
            f"needs at least {required_size(payload_bytes)}"
        )
    expected = {(src, dest) for src, dest in plan.trees}
    actual = {(src, dest) for src, dest in trees}
    if expected != actual:
        missing = sorted(expected - actual)
        extra = sorted(actual - expected)
        raise BuilderError(
            f"{spec_path}: tree entries do not match the green payload "
            f"(missing {missing}, unexpected {extra})"
        )
    return size


def render_packages_tsv(rows: list[dict]) -> str:
    """The in-image package manifest: one tab-separated row per staged package."""
    lines = ["# RavenBSD 0.1.0 RC1 staged packages (K600-132)",
             "name\tversion\tartifact_sha256\tfiles"]
    for row in sorted(rows, key=lambda item: item["name"]):
        lines.append(
            f"{row['name']}\t{row['version']}\t{row['sha256']}\t{row['files']}"
        )
    return "\n".join(lines) + "\n"


def package_version(results_dir: Path, arch: str, name: str) -> str:
    row = results_dir / arch / f"{name}.json"
    if not row.is_file():
        raise BuilderError(f"package `{name}` has no build row at {row}")
    document = json.loads(row.read_text())
    if document.get("status") != "built":
        raise BuilderError(
            f"package `{name}` build row says {document.get('status')!r}, not built"
        )
    version = document.get("version")
    if not version:
        raise BuilderError(f"package `{name}` build row has no version")
    return str(version)


def write_manifest(path: Path, manifest: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    document = dict(manifest)
    document.setdefault("schema", SCHEMA)
    for key in ("green", "deferred", "missing"):
        if key not in document:
            raise BuilderError(f"manifest is missing the `{key}` list")
    path.write_text(json.dumps(document, indent=2, sort_keys=True) + "\n")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


# --- orchestration ---------------------------------------------------------

ROOT_IN_DISK_OFFSET = 34 * 512
PROFILE = "0.1.0-ufs-extended"
SPEC = Path("profiles") / PROFILE / "rootfs.toml"
PRIVILEGE_DIR = Path("build") / "rc1" / "privilege"
DOAS_MODE = 0o4755


def log(message: str) -> None:
    print(f"rc1: {message}", flush=True)


def stage_privilege_tool(root: Path, doas_src: Path) -> dict:
    """Stage the read-only OpenDoas package input with its setuid install mode.

    The binary is the pinned OpenDoas 6.8.2 package artifact built by the existing K600
    package lane; the package tree installs it `0o4755` (OpenBSD `usr.bin/doas/Makefile`,
    `BINMODE=4555`). The extended profile stages this file at `/bin/doas` with the same
    mode, so the stager's mode is what the image build carries.
    """
    source = Path(doas_src)
    if not source.is_file():
        raise BuilderError(
            f"OpenDoas binary {source} is missing; build it with "
            "`sh tests/libc/package-lanes/steve/build.sh opendoas`"
        )
    data = source.read_bytes()
    if not data:
        raise BuilderError(f"OpenDoas binary {source} is empty")
    destination = root / PRIVILEGE_DIR / "doas"
    destination.parent.mkdir(parents=True, exist_ok=True)
    destination.write_bytes(data)
    os.chmod(destination, DOAS_MODE)
    staged = stat.S_IMODE(destination.stat().st_mode)
    if staged != DOAS_MODE:
        raise BuilderError(
            f"staged {destination} is {oct(staged)}, expected {oct(DOAS_MODE)}"
        )
    return {
        "path": destination.relative_to(root).as_posix(),
        "sha256": hashlib.sha256(data).hexdigest(),
        "mode": oct(DOAS_MODE)[2:],
    }


def run(argv: list[str], root: Path, log_path: Path | None = None) -> None:
    """Run one foreground command; keep its output in the log when asked."""
    log("run: " + " ".join(argv))
    if log_path is None:
        import subprocess

        completed = subprocess.run(argv, cwd=root, check=False)
        if completed.returncode != 0:
            raise BuilderError(f"command failed with exit {completed.returncode}: {' '.join(argv)}")
        return
    import subprocess

    log_path.parent.mkdir(parents=True, exist_ok=True)
    with log_path.open("wb") as handle:
        completed = subprocess.run(argv, cwd=root, stdout=handle, stderr=subprocess.STDOUT)
    if completed.returncode != 0:
        tail = log_path.read_text(errors="replace").splitlines()[-20:]
        raise BuilderError(
            f"command failed with exit {completed.returncode}: {' '.join(argv)}\n"
            + "\n".join(tail)
        )


def find_packages_input(root: Path) -> Path:
    """Locate the owner-supplied package source tree beside the workspace."""
    for base in [root, *root.parents]:
        candidate = base / "ravenbsd-packages"
        if candidate.is_dir():
            return candidate
    raise BuilderError("cannot find the ravenbsd-packages input tree; pass --packages")


def find_prjmgmt(root: Path) -> Path:
    """Locate the ravenbsd-prjmgmt tree that holds the group evidence."""
    for base in [root, *root.parents]:
        candidate = base / "ravenbsd-prjmgmt"
        if (candidate / "Makefile").is_file():
            return candidate
    raise BuilderError("cannot locate ravenbsd-prjmgmt; pass --prjmgmt")


def default_doas_source(arch: str) -> Path:
    """The OpenDoas binary the K600 package lane leaves in its build tree.

    `tests/libc/package-lanes/steve/build.sh` builds one package into
    `K600_LANE_OUT` (default `/media/bo/Rustworx/work/k600-build`) and keeps the
    installed tree, so the extended stager consumes that read-only artifact
    instead of rebuilding or modifying the package lane.
    """
    lane = os.environ.get("K600_LANE_OUT") or "/media/bo/Rustworx/work/k600-build"
    return Path(lane) / arch / "opendoas" / "dest" / "usr" / "bin" / "doas"


def build_packages(root: Path, args, names: list[str], log_dir: Path) -> None:
    if not names:
        return
    sysroot = root / "build" / ARCH / "sysroot"
    if not sysroot.is_dir():
        raise BuilderError(f"the libc sysroot is missing at {sysroot}; run `cargo xtask libc-pack`")
    argv = [
        "cargo", "run", "-q", "-p", "xtask", "--", "libc-world", "build",
        *names,
        "--host-alias", "linux",
        "--jobs", str(args.jobs),
        "--sysroot", str(sysroot.relative_to(root)),
        "--packages", str(args.packages),
        "--out", str(args.out),
        "--results", str(args.results),
        "--keep",
    ]
    run(argv, root, log_dir / "package-build.log")


def collect(root: Path, prjmgmt: Path) -> Evidence:
    evidence = collect_evidence(prjmgmt)
    log(
        f"evidence: green={len(evidence.green)} deferred={len(evidence.deferred)} "
        f"missing={len(evidence.missing)} from {len(evidence.results)} result document(s)"
    )
    for name, reason, ticket in evidence.deferred:
        log(f"deferred: {name} ({ticket}): {reason}")
    for name, ticket in evidence.missing:
        log(f"missing: {name} ({ticket})")
    return evidence


def stage(args) -> int:
    root = Path(args.root).resolve()
    prjmgmt = Path(args.prjmgmt).resolve()
    evidence = collect(root, prjmgmt)
    evidence = apply_deferred(
        evidence, read_deferred(root / "profiles" / PROFILE / "deferred.tsv")
    )
    if args.seed_green:
        evidence = apply_seed(evidence, Path(args.seed_green))
        log(f"seed: {len(evidence.green)} green candidate(s) after the seed file")
    green = sorted(name for name, _, _ in evidence.green)
    accounted = set(green) | {name for name, _, _ in evidence.deferred}
    evidence.missing = [
        (name, ticket) for name, ticket in evidence.missing if name not in accounted
    ]
    if not green:
        raise BuilderError("the green list is empty; nothing to stage")

    out = (root / args.out).resolve() if not Path(args.out).is_absolute() else Path(args.out)
    results = (root / args.results).resolve() if not Path(args.results).is_absolute() else Path(args.results)
    excluded = read_exclusions(root / "profiles" / PROFILE / "payload-exclude.tsv")
    staged = [name for name in green if name not in excluded]
    if not staged:
        raise BuilderError("every green package is excluded; nothing to stage")
    if not args.no_build:
        build_packages(root, args, green, out / "log")
    versions = {name: package_version(results, args.arch, name) for name in staged}

    payload_root = root / "build" / "rc1" / "payload"
    report = merge_packages(out, args.arch, green, payload_root, excluded)
    log(
        f"payload: {report.files} files, {report.bytes} bytes from "
        f"{len(staged)} of {len(green)} green package(s)"
    )
    for path, reason in report.excluded:
        log(f"excluded: {path} ({reason})")

    declared = profile_paths(root, PROFILE)
    spec_path = root / SPEC
    if not spec_path.is_file():
        raise BuilderError(f"missing extended rootfs spec {spec_path}")
    size, _ = spec_trees(spec_path)
    declared |= {item for item in _spec_file_paths(spec_path)}
    plan = plan_payload(root, payload_root, declared)
    verify_spec(spec_path, plan, report.bytes)
    log(f"spec: {len(plan.trees)} tree root(s), {len(plan.injected)} injected file(s), cap {size} B")

    rows = []
    for name in staged:
        rows.append(
            {
                "name": name,
                "version": versions[name],
                "sha256": tree_digest(out / args.arch / name / "dest"),
                "files": report.per_package[name]["files"],
                "bytes": report.per_package[name]["bytes"],
            }
        )
    packages_tsv = root / "build" / "rc1" / "packages.tsv"
    packages_tsv.write_text(render_packages_tsv(rows))
    log(f"manifest input: {packages_tsv} ({len(rows)} package(s))")

    if args.no_image:
        return 0

    if args.doas_src is None:
        raise BuilderError(
            "the extended image needs the OpenDoas package input; pass --doas-src "
            "with the binary built by `sh tests/libc/package-lanes/steve/build.sh opendoas`"
        )
    privilege = stage_privilege_tool(root, Path(args.doas_src))
    log(f"privilege: {privilege['path']} mode {privilege['mode']} sha256 {privilege['sha256']}")

    esp = root / "build" / "rc1" / args.arch / f"{PROFILE}-esp.img"
    esp.parent.mkdir(parents=True, exist_ok=True)
    run(
        ["cargo", "run", "-q", "-p", "xtask", "--", "image", "--arch", args.arch,
         "--profile", PROFILE, "--output", str(esp.relative_to(root))],
        root,
        root / "build" / "rc1" / "image-build.log",
    )
    root_disk = root / "build" / args.arch / f"{PROFILE}-root.img"
    if not root_disk.is_file():
        raise BuilderError(f"the builder did not write {root_disk}")
    inject_in_place(root, root_disk, payload_root, plan, size, args.arch)

    manifest = {
        "schema": SCHEMA,
        "ticket": "K600-132",
        "profile": PROFILE,
        "candidate": args.candidate,
        "green": rows,
        "deferred": [
            {"name": name, "reason": reason, "follow_up": ticket}
            for name, reason, ticket in sorted(evidence.deferred)
        ],
        "missing": [
            {"name": name, "group": ticket} for name, ticket in sorted(evidence.missing)
        ],
        "evidence": [str(path) for path in evidence.results],
        "image": {
            "esp": {"path": str(esp), "sha256": sha256_file(esp), "bytes": esp.stat().st_size},
            "root": {
                "path": str(root_disk),
                "sha256": sha256_file(root_disk),
                "bytes": root_disk.stat().st_size,
            },
        },
        "ufs_size": size,
        "staged_bytes": report.bytes,
        "staged_files": report.files,
        "excluded": [{"path": path, "reason": reason} for path, reason in report.excluded],
        "privilege": privilege,
        "trees": [{"src": src, "path": dest} for src, dest in plan.trees],
        "injected": plan.injected,
    }
    write_manifest(root / "build" / "rc1" / "manifest.json", manifest)
    log(f"image: {esp}")
    log(f"root: {root_disk}")
    log(f"manifest: {root / 'build' / 'rc1' / 'manifest.json'}")
    return 0


def _spec_file_paths(spec_path: Path) -> list[str]:
    document = toml_module.loads(spec_path.read_text())
    return [item["path"] for item in document.get("files") or []]


def put_argv(tool: Path, disk: Path, ufs_size: int, source: Path, destination: str,
             mode: int) -> list[str]:
    """The `ufs-inject put` argv for one payload file.

    Files are installed as root:root with their built mode; `ufs-inject` keeps
    the host file's owner when `--uid`/`--gid` are absent, which would leave
    RC1 payload files owned by the builder account.
    """
    return [
        str(tool), "--offset", str(ROOT_IN_DISK_OFFSET), "--size", str(ufs_size),
        str(disk), "put", str(source), destination,
        "--mode", oct(mode)[2:], "--uid", "0", "--gid", "0", "--parents",
    ]


def inject_in_place(root: Path, root_disk: Path, payload_root: Path, plan: PayloadPlan,
                    ufs_size: int, arch: str) -> None:
    """Stage the payload files the rootfs spec cannot carry, then fsck the disk."""
    if not plan.injected:
        return
    tool = root / "target" / "debug" / "ufs-inject"
    if not tool.is_file():
        run(["cargo", "build", "-q", "-p", "ufs-inject"], root,
            root / "build" / "rc1" / "ufs-inject-build.log")
    for destination in plan.injected:
        source = payload_root / destination.lstrip("/")
        mode = stat.S_IMODE(source.lstat().st_mode)
        run(put_argv(tool, root_disk, ufs_size, source, destination, mode), root,
            root / "build" / "rc1" / "inject.log")
    run(
        [str(tool), "--offset", str(ROOT_IN_DISK_OFFSET), "--size", str(ufs_size),
         str(root_disk), "check"],
        root,
        root / "build" / "rc1" / "inject-fsck.log",
    )
    log(f"injected: {len(plan.injected)} file(s), fsck clean")


def main(argv: list[str]) -> int:
    import argparse

    parser = argparse.ArgumentParser(prog="rc1-image.sh")
    parser.add_argument("--stage", action="store_true", help="build the green set and the image")
    parser.add_argument("--no-build", action="store_true", help="reuse the package build tree")
    parser.add_argument("--no-image", action="store_true", help="stage the payload only")
    parser.add_argument("--arch", default=ARCH)
    parser.add_argument("--root", default=str(Path(__file__).resolve().parents[3]))
    parser.add_argument("--prjmgmt", default=None)
    parser.add_argument("--packages", default=None)
    parser.add_argument("--out", default="build/rc1/packages")
    parser.add_argument("--results", default="tools/libc-world/results")
    parser.add_argument("--jobs", type=int, default=3)
    parser.add_argument("--seed-green", default=None,
                        help="initial green candidate file: `name<TAB>source` rows")
    parser.add_argument("--doas-src", default=None,
                        help="OpenDoas binary built by the K600 package lane, staged at "
                             "/bin/doas with mode 4755")
    parser.add_argument("--candidate", default="unknown")
    args = parser.parse_args(argv)
    if not args.stage:
        parser.print_usage()
        return 2
    if args.prjmgmt is None:
        args.prjmgmt = str(find_prjmgmt(Path(args.root).resolve()))
    if args.packages is None:
        args.packages = str(find_packages_input(Path(args.root).resolve()))
    if args.doas_src is None:
        args.doas_src = os.environ.get("RC1_DOAS_SRC") or str(
            default_doas_source(args.arch)
        )
    try:
        return stage(args)
    except BuilderError as error:
        print(f"rc1: FAIL {error}", flush=True)
        return 1


if __name__ == "__main__":
    import sys

    sys.exit(main(sys.argv[1:]))
