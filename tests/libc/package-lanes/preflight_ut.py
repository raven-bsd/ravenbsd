#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Unit tests for the K600 all-preflight inventory checker."""

from __future__ import annotations

import json
import shutil
import tempfile
import unittest
from pathlib import Path

import preflight

REAL_ROOT = Path(__file__).resolve().parents[3]
REAL_LANES = REAL_ROOT / "tests/libc/package-lanes"
REAL_INVENTORY = REAL_LANES / "inventory.json"

GENERIC_LANE = """#!/bin/sh
set -eu
package=$1
cargo run -q -p libc-world -- build "$package" --results "$RESULTS"
"""

DEDICATED_LANE = """#!/bin/sh
set -eu
RESULTS=${RESULTS:-/tmp/results}
cargo run -q -p libc-world -- build pkg-a --results "$RESULTS"
"""

GATE_LANE = """#!/bin/sh
set -eu
LANE_PACKAGES="pkg-a"
for package in $LANE_PACKAGES; do
    cargo run -q -p libc-world -- build "$package" --results "$RESULTS"
done
"""


def write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def make_fixture(root: Path, packages: list[str], *, generic: bool = True) -> None:
    world = ["schema = 1"]
    for name in packages:
        world.append("[[package]]")
        world.append(f'name = "{name}"')
    write(root / "libc/ravenlibc/world.toml", "\n".join(world) + "\n")
    lanes = root / "tests/libc/package-lanes"
    if generic:
        write(lanes / "steve/build.sh", GENERIC_LANE)
    write(lanes / "lane/pkg-a/build.sh", DEDICATED_LANE)
    inventory = {
        "version": 1,
        "ticket": "S969-K600-ALL-PREFLIGHT",
        "target": len(packages),
        "arch": "x86_64",
        "results": "tickets/evidence/artifacts/S969-K600-ALL-PREFLIGHT/results",
        "packages": [
            {"n": index + 1, "name": name, "lane": "lane/pkg-a/build.sh" if name == "pkg-a" else "steve/build.sh"}
            for index, name in enumerate(packages)
        ],
    }
    write(lanes / "inventory.json", json.dumps(inventory))


class FixtureCase(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        make_fixture(self.root, ["pkg-a", "pkg-b"])

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def check(self, **overrides):
        kwargs = {
            "root": self.root,
            "lanes": self.root / "tests/libc/package-lanes",
            "inventory": self.root / "tests/libc/package-lanes/inventory.json",
            "arch": "x86_64",
            "results": "tickets/evidence/artifacts/S969-K600-ALL-PREFLIGHT/results",
        }
        kwargs.update(overrides)
        return preflight.check(**kwargs)


class InventoryPassTest(FixtureCase):
    def test_fixture_passes(self) -> None:
        report = self.check()
        self.assertTrue(report["passed"])
        self.assertEqual(report["expected"], 2)
        self.assertEqual(report["covered"], 2)
        self.assertEqual(report["missing"], [])
        results = {item["name"]: item["result"] for item in report["packages"]}
        self.assertEqual(
            results["pkg-a"],
            "tickets/evidence/artifacts/S969-K600-ALL-PREFLIGHT/results/x86_64/pkg-a.json",
        )


class InventoryFailureTest(FixtureCase):
    def test_missing_dedicated_lane_fails(self) -> None:
        (self.root / "tests/libc/package-lanes/lane/pkg-a/build.sh").unlink()
        report = self.check()
        self.assertFalse(report["passed"])
        self.assertEqual([item["name"] for item in report["missing"]], ["pkg-a"])
        self.assertEqual(report["missing"][0]["reason"], "no_lane_script")

    def test_missing_generic_lane_fails(self) -> None:
        (self.root / "tests/libc/package-lanes/steve/build.sh").unlink()
        report = self.check()
        self.assertFalse(report["passed"])
        self.assertEqual([item["name"] for item in report["missing"]], ["pkg-b"])

    def test_missing_result_binding_fails(self) -> None:
        write(
            self.root / "tests/libc/package-lanes/lane/pkg-a/build.sh",
            "#!/bin/sh\ncargo run -q -p libc-world -- build pkg-a\n",
        )
        report = self.check()
        self.assertFalse(report["passed"])
        self.assertEqual(report["missing"][0]["reason"], "no_result_path")

    def test_duplicate_route_fails(self) -> None:
        write(
            self.root / "tests/libc/package-lanes/lane2/pkg-a/build.sh",
            DEDICATED_LANE,
        )
        report = self.check()
        self.assertFalse(report["passed"])
        reasons = {item["reason"] for item in report["missing"]}
        self.assertIn("duplicate_lane", reasons)

    def test_missing_world_row_fails(self) -> None:
        write(self.root / "libc/ravenlibc/world.toml", 'schema = 1\n[[package]]\nname = "pkg-b"\n')
        report = self.check()
        self.assertFalse(report["passed"])
        self.assertEqual(report["missing"][0]["reason"], "no_world_row")

    def test_inventory_count_mismatch_fails(self) -> None:
        path = self.root / "tests/libc/package-lanes/inventory.json"
        data = json.loads(path.read_text(encoding="utf-8"))
        data["target"] = 3
        path.write_text(json.dumps(data), encoding="utf-8")
        with self.assertRaises(preflight.InventoryError):
            self.check()

    def test_gate_lane_covers_package(self) -> None:
        (self.root / "tests/libc/package-lanes/lane/pkg-a/build.sh").unlink()
        write(self.root / "tests/libc/package-lanes/lane/gate.sh", GATE_LANE)
        path = self.root / "tests/libc/package-lanes/inventory.json"
        data = json.loads(path.read_text(encoding="utf-8"))
        data["packages"][0]["lane"] = "lane/gate.sh"
        path.write_text(json.dumps(data), encoding="utf-8")
        report = self.check()
        self.assertTrue(report["passed"])


class RealInventoryTest(unittest.TestCase):
    def test_real_inventory_and_tree_pass(self) -> None:
        report = preflight.check(
            root=REAL_ROOT,
            lanes=REAL_LANES,
            inventory=REAL_INVENTORY,
            arch="x86_64",
            results="tickets/evidence/artifacts/S969-K600-ALL-PREFLIGHT/results",
        )
        self.assertTrue(report["passed"])
        self.assertEqual(report["expected"], 100)
        self.assertEqual(report["covered"], 100)
        self.assertEqual(report["missing"], [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
