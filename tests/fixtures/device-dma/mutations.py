#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Run production DMA tests against isolated translation/bounds/hint mutants."""
import os
from pathlib import Path
import subprocess
import tempfile

root = Path(__file__).resolve().parents[3]
scratch = Path(os.environ.get("RAVEN_TEST_TMP", root / "build"))
mutants = [
    ("soc-alias", "dma_range.rs",
     "self.bus_base.checked_add(offset)", "physical.checked_add(0xc0000000)"),
    ("missing-lower-bound", "dma_range.rs",
     "u64::try_from(min).ok()?", "0"),
    ("stale-hint", "dma_range.rs",
     "self.0.retain(|(id, _)| *id != pid);",
     "if selection == DmaSelection::Fallback { return; }\nself.0.retain(|(id, _)| *id != pid);"),
    ("first-range-only", "dma_fdt.rs",
     "Ok(ranges)\n}", "Ok(ranges.into_iter().take(1).collect())\n}"),
    ("pci-reg-only", "dma_fdt.rs",
     "if is_pci(node) && pci_aperture_contains", "if false && pci_aperture_contains"),
    ("pci-partial-map", "dma_fdt.rs",
     "phys >= base && end <= limit", "phys >= base && phys < limit"),
    ("pci-untranslated", "dma_fdt.rs",
     "translate_address(&node, parent_base).ok_or(())?", "parent_base"),
    ("pci-io-as-memory", "dma_fdt.rs",
     "matches!((flags >> 24) & 3, 2 | 3)", "matches!((flags >> 24) & 3, 1 | 2 | 3)"),
]
for name, filename, old, new in mutants:
    with tempfile.TemporaryDirectory(prefix=f"device-dma-{name}-", dir=scratch) as tmp:
        work = Path(tmp)
        (work / "src").mkdir()
        for module in ("dma_range.rs", "dma_fdt.rs"):
            text = (root / "kernel/src/driver" / module).read_text()
            if module == filename:
                assert text.count(old) == 1, (name, old)
                text = text.replace(old, new)
            (work / "src" / module).write_text(text)
        (work / "src/dma_ut.rs").write_text((root / "tests/fixtures/device-dma/src/dma_ut.rs").read_text())
        (work / "src/lib.rs").write_text(
            "//! Isolated regression mutation.\n"
            "#![cfg(test)]\nmod fdt { pub use raven_fdt_lite::{Fdt,Node,translate_address}; }\n"
            "mod dma_range; mod dma_fdt; mod dma_ut;\n")
        (work / "Cargo.toml").write_text(
            '[workspace]\n[package]\nname="device-dma-mutant"\nversion="0.0.0"\nedition="2024"\n'
            f'[dependencies]\nraven-fdt-lite={{path="{root / "crates/raven-fdt-lite"}"}}\n')
        result = subprocess.run(
            ["cargo", "nextest", "run", "--manifest-path", str(work / "Cargo.toml")],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
            timeout=12, env=dict(os.environ, CARGO_TARGET_DIR=str(root / "build/device-dma-mutants")))
        if result.returncode != 100 or "FAIL" not in result.stdout:
            raise SystemExit(f"{name}: not killed by assertions\n{result.stdout}")
        print(f"{name}: killed by production-test assertions", flush=True)
