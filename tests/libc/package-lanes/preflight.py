#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""K600 all-preflight inventory check.

The second K600 ``libc-world build --all`` runs only after the 100 real apps
from the S867 audit are individually buildable. This check reads the frozen
inventory, resolves the lane script that builds each expected package and
records the result path the lane writes, without running any package build.

A package is covered when its inventory lane script is a builder for exactly
that package (a dedicated ``<lane>/<package>/build.sh`` or a lane gate that
lists the package), or when it uses the generic ``steve/build.sh`` lane. The
lane must pass ``--results`` so the caller can bind the planned result file.
A package with no lane script, no result binding, no world row or more than
one claiming lane is a missing inventory entry and fails the check.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

TICKET = "S969-K600-ALL-PREFLIGHT"
DEFAULT_RESULTS = "tickets/evidence/artifacts/S969-K600-ALL-PREFLIGHT/results"

LANE_PACKAGES = re.compile(r'^(?:LANE_PACKAGES|lane_packages)="([^"]*)"$', re.M)
WORLD_NAME = re.compile(r'^name\s*=\s*"([^"]+)"\s*$', re.M)
DYNAMIC_BUILD = re.compile(r'build\s+"(?:\$package|\$1|\$name)"')


class InventoryError(Exception):
    """The inventory or one of its inputs cannot be read or is malformed."""


def load_json(path: Path) -> dict:
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as error:
        raise InventoryError(f"cannot read {path}: {error}") from error
    try:
        data = json.loads(text)
    except json.JSONDecodeError as error:
        raise InventoryError(f"{path} is not JSON: {error}") from error
    if not isinstance(data, dict):
        raise InventoryError(f"{path} is not a JSON object")
    return data


def load_inventory(path: Path, lanes: Path) -> dict:
    data = load_json(path)
    if data.get("version") != 1:
        raise InventoryError(f"{path}: unsupported version {data.get('version')!r}")
    target = data.get("target")
    if not isinstance(target, int) or isinstance(target, bool) or target <= 0:
        raise InventoryError(f"{path}: target must be a positive integer")
    packages = data.get("packages")
    if not isinstance(packages, list):
        raise InventoryError(f"{path}: packages must be a list")
    if len(packages) != target:
        raise InventoryError(
            f"{path}: target {target} does not match {len(packages)} package entries"
        )
    seen: set[str] = set()
    for index, entry in enumerate(packages):
        if not isinstance(entry, dict):
            raise InventoryError(f"{path}: package {index} is not an object")
        name = entry.get("name")
        lane = entry.get("lane")
        if not isinstance(name, str) or not name:
            raise InventoryError(f"{path}: package {index} has no name")
        if name in seen:
            raise InventoryError(f"{path}: duplicate package name {name!r}")
        seen.add(name)
        if not isinstance(lane, str) or not lane:
            raise InventoryError(f"{path}: package {name} has no lane")
        relative = Path(lane)
        if relative.is_absolute() or ".." in relative.parts:
            raise InventoryError(f"{path}: package {name} lane {lane!r} is not relative")
        if not (lanes / relative).is_file():
            # The missing lane is reported per package by check(); keep loading
            # the rest so the report names every absent script.
            continue
    return data


def world_rows(path: Path) -> set[str]:
    try:
        return set(WORLD_NAME.findall(path.read_text(encoding="utf-8")))
    except OSError as error:
        raise InventoryError(f"cannot read {path}: {error}") from error


def lane_package_names(text: str) -> list[str]:
    match = LANE_PACKAGES.search(text)
    return match.group(1).split() if match else []


def is_builder(text: str, package: str) -> bool:
    if "libc-world" not in text:
        return False
    return f"build {package}" in text or bool(DYNAMIC_BUILD.search(text))


def lane_kind(text: str, package: str, lane: Path) -> str | None:
    if lane.parent.name == package:
        return "dedicated" if is_builder(text, package) else None
    if package in lane_package_names(text):
        return "gate" if is_builder(text, package) else None
    if lane.name == "build.sh" and DYNAMIC_BUILD.search(text):
        return "generic"
    return None


def scan_claims(lanes: Path) -> dict[str, list[str]]:
    claims: dict[str, list[str]] = {}
    for lane in sorted(path for path in lanes.iterdir() if path.is_dir()):
        gate = lane / "gate.sh"
        if gate.is_file():
            text = gate.read_text(encoding="utf-8", errors="replace")
            for package in lane_package_names(text):
                claims.setdefault(package, []).append(str(gate.relative_to(lanes)))
        for package_dir in sorted(path for path in lane.iterdir() if path.is_dir()):
            for script in sorted(package_dir.glob("*.sh")):
                text = script.read_text(encoding="utf-8", errors="replace")
                if is_builder(text, package_dir.name):
                    claims.setdefault(package_dir.name, []).append(
                        str(script.relative_to(lanes))
                    )
    return claims


def check(
    *,
    root: Path,
    lanes: Path,
    inventory: Path,
    arch: str,
    results: str,
) -> dict:
    root = Path(root)
    lanes = Path(lanes)
    inventory = Path(inventory)
    if not lanes.is_dir():
        raise InventoryError(f"package lane directory missing: {lanes}")
    if not inventory.is_file():
        raise InventoryError(f"inventory missing: {inventory}")
    world_path = root / "libc/ravenlibc/world.toml"
    if not world_path.is_file():
        raise InventoryError(f"world manifest missing: {world_path}")

    data = load_inventory(inventory, lanes)
    world = world_rows(world_path)
    claims = scan_claims(lanes)
    expected_names = {entry["name"] for entry in data["packages"]}

    packages: list[dict] = []
    missing: list[dict] = []
    for entry in data["packages"]:
        name = entry["name"]
        lane_rel = entry["lane"]
        lane = lanes / lane_rel
        result = f"{results.rstrip('/')}/{arch}/{name}.json"
        record = {"n": entry.get("n"), "name": name, "lane": lane_rel, "result": result}
        reason = None
        if not lane.is_file():
            reason = "no_lane_script"
        else:
            text = lane.read_text(encoding="utf-8", errors="replace")
            if "--results" not in text:
                reason = "no_result_path"
            elif lane_kind(text, name, lane) is None:
                reason = "not_a_builder"
            elif name not in world:
                reason = "no_world_row"
            else:
                other = [claim for claim in claims.get(name, []) if claim != lane_rel]
                if other:
                    reason = "duplicate_lane"
                    record["other_lanes"] = sorted(other)
        if reason is None:
            record["kind"] = lane_kind(text, name, lane)
        else:
            record["reason"] = reason
            missing.append({"name": name, "reason": reason})
        packages.append(record)

    duplicates = [
        {"name": name, "lanes": sorted(paths)}
        for name, paths in sorted(claims.items())
        if len(paths) > 1
    ]
    extra = sorted(name for name in claims if name not in expected_names)
    report = {
        "version": 1,
        "ticket": TICKET,
        "arch": arch,
        "target": data["target"],
        "expected": len(data["packages"]),
        "covered": len(data["packages"]) - len(missing),
        "missing": missing,
        "duplicates": duplicates,
        "extra": extra,
        "packages": packages,
    }
    report["passed"] = not missing and report["covered"] == data["target"]
    return report


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[3])
    parser.add_argument("--lanes", type=Path)
    parser.add_argument("--inventory", type=Path)
    parser.add_argument("--arch")
    parser.add_argument("--results")
    parser.add_argument("--json", type=Path, help="write the full report as JSON")
    args = parser.parse_args(argv)

    root = args.root.resolve()
    lanes = (args.lanes or root / "tests/libc/package-lanes").resolve()
    inventory = (args.inventory or lanes / "inventory.json").resolve()
    try:
        data = load_json(inventory)
        arch = args.arch or data.get("arch") or "x86_64"
        results = args.results or data.get("results") or DEFAULT_RESULTS
        report = check(
            root=root, lanes=lanes, inventory=inventory, arch=arch, results=results
        )
    except InventoryError as error:
        print(f"preflight: {error}", file=sys.stderr)
        return 2

    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(
        f"preflight: inventory={inventory} target={report['target']} "
        f"expected={report['expected']} covered={report['covered']} "
        f"missing={len(report['missing'])} duplicates={len(report['duplicates'])} "
        f"extra={len(report['extra'])}"
    )
    for item in report["missing"]:
        print(f"preflight: missing {item['name']}: {item['reason']}")
    for item in report["duplicates"]:
        print(f"preflight: duplicate {item['name']}: {', '.join(item['lanes'])}")
    print("preflight: PASSED" if report["passed"] else "preflight: FAILED")
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
