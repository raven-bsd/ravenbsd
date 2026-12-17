#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Compile isolated regressions against the real host tests."""
import pathlib
import resource
import subprocess
import tempfile

root = pathlib.Path(__file__).resolve().parents[2]
resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
mutations = [
    ("full-frame-rx", "net.c", "uint8_t frame[1518]", "uint8_t frame[64]", "ethernet.c"),
    ("ring-index-bound", "nic_ring.c", "if (count > 8)", "if (count > 9)", "nic_ring.c"),
    ("dma-capacity", "bus_dma.c",
     "window.clusters = (int)(size / MCLBYTES);",
     "window.clusters = MIN(64, (int)(size / MCLBYTES));", "runtime.c"),
    ("dma-overlap", "bus_dma.c",
     "for (i = window.clusters - 1; i >= 0; i--)",
     "for (i = 0; i < window.clusters; i++)", "runtime.c"),
    ("tx-reservation", "bus_dma.c",
     "window.cluster_used[i] = 2;", "window.cluster_used[i] = 0;", "runtime.c"),
    ("dma-console-flood", "bus_dma.c",
     "if (rump_host_trace)", "if (true)", "runtime.c"),
    ("rx-console-flood", "net.c",
     "if (rump_host_trace)", "if (true)", "ethernet.c"),
]
for name, source, before, after, test in mutations:
    text = (root / "addons/drivers/rump/src" / source).read_text()
    assert before in text, name
    with tempfile.TemporaryDirectory(prefix="rump-mutation-", dir=root / "build") as directory:
        directory = pathlib.Path(directory)
        mutant = directory / source
        mutant.write_text(text.replace(before, after))
        command = [
            "clang", "-std=gnu11", "-ffunction-sections", "-fdata-sections",
            "-Iaddons/drivers/rump/include", "-Ibuild/rump-host-aarch64-genet/include",
            str(root / "tests/rump-host" / test), str(mutant),
        ]
        if test == "runtime.c":
            command.append("addons/drivers/rump/src/callout.c")
        if test == "ethernet.c":
            command.append("addons/drivers/rump/src/mbuf.c")
        command += ["-Wl,--gc-sections", "-o", str(directory / "test")]
        subprocess.run(command, cwd=root, check=True, timeout=5)
        result = subprocess.run([directory / "test"], capture_output=True, timeout=3)
        assert result.returncode == -6, (name, result.returncode, result.stderr)
        assert b"Assertion" in result.stderr, result.stderr
        print(f"{name}: killed by test assertion")
        print(result.stderr.decode().strip())
