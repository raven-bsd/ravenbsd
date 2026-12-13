#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""DTrace §9 live acceptance. Raw frames supplement, never replace, dtrace report."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import struct
import subprocess
import sys
import time
import zlib

# Importing the oracle from unit tests must not write binary results into the
# product source tree; provenance intentionally does not waive generated files.
sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[3]
CELLS = (
    "fs-x86_64-tcg1", "fs-x86_64-tcg4", "fs-x86_64-kvm4",
    "fs-aarch64-tcg4", "pager-x86_64-tcg4",
    "boot-x86_64-kvm4", "boot-aarch64-tcg4",
)
EXTRA_CELLS = ("boot-x86_64-tcg4",)
FIELDS = ("seq ns root id parent detail pid peer_pid tid peer_tid op status "
          "cpu kind parent_kind role peer_role aux").split()


def require(condition, message):
    if not condition:
        raise ValueError(message)


def sha(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for data in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(data)
    return digest.hexdigest()


def fresh_output(path):
    Path(path).mkdir(parents=True, exist_ok=False)


def command(out, name, argv, cap, env=None, expected=0):
    """Own and reap the whole command group on controller failure, including QEMU."""
    started = time.monotonic()
    with (out / (name + ".log")).open("wb") as stream:
        process = subprocess.Popen(
            argv, cwd=ROOT, stdout=stream, stderr=subprocess.STDOUT,
            env=env, start_new_session=True,
        )
        try:
            code = process.wait(timeout=cap)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=5)
            code = 124
    result = {"argv": argv, "cap_seconds": cap, "exit": code,
              "seconds": round(time.monotonic() - started, 3),
              "log_sha256": sha(out / (name + ".log"))}
    (out / (name + ".command.json")).write_text(json.dumps(result, indent=2) + "\n")
    require(code == expected, f"{name}: exit {code}, expected {expected}; see {out}")
    return (out / (name + ".log")).read_text(errors="replace")


def events(text):
    records, begun, ended = [], set(), set()
    for line in text.splitlines():
        if not line.startswith("DTR1 "):
            continue
        prefix, checksum = line.rsplit(" ", 1)
        require(checksum == f"{zlib.crc32(prefix.encode()):08x}", "frame checksum")
        words = prefix.split()
        generation = int(words[2])
        if words[1] == "BEGIN":
            require(generation not in begun, "repeated BEGIN")
            begun.add(generation)
        elif words[1] == "END":
            require(generation in begun and generation not in ended, "foreign/repeated END")
            ended.add(generation)
        elif words[1] == "EV":
            require(generation in begun and generation not in ended, "event outside capture")
            data = bytes.fromhex(words[3])
            require(len(data) == 88, "V1 stride")
            record = dict(zip(FIELDS, struct.unpack("<8Q3Ii2H4B", data)))
            record["generation"] = generation
            records.append(record)
        else:
            raise ValueError("unknown DTR1 frame")
    require(begun, "missing BEGIN")
    require(begun == ended, "missing END")
    return records


def node(record):
    kind = record["kind"]
    return (1 if kind in (1, 2) else 2 if kind in (*range(3, 9), 18, 19)
            else 3 if kind in (12, 13, 14) else 4, record["id"])


def descends(child, ancestor, records):
    parents = {node(r): (r["parent_kind"], r["parent"]) for r in records}
    key, seen = (child["parent_kind"], child["parent"]), set()
    while key != (0, 0) and key not in seen:
        if key == node(ancestor):
            return True
        seen.add(key)
        key = parents.get(key, (0, 0))
    return False


def storage_chain(records, phase, pid=None):
    """Find one same-root real file -> ufs circuit, not an opcode/time heuristic."""
    for file in records:
        if (file["kind"], file["peer_role"], file["op"]) != (3, 1, 2):
            continue
        if pid is not None and file["pid"] != pid:
            continue
        chain = [r for r in records if r["root"] == file["root"]]
        same = lambda r, request: r["id"] == request["id"] and r["kind"] in range(3, 9)
        received = [r for r in chain if same(r, file) and r["kind"] == 4]
        handlers = [r for r in chain if same(r, file) and r["kind"] == 5]
        ufs = [r for r in chain if r["kind"] == 3 and r["peer_role"] == 2
               and r["op"] == 2 and descends(r, file, chain)]
        if not (received and handlers and ufs):
            continue
        require(handlers[0]["peer_tid"] != received[0]["peer_tid"], "file handler not a worker")
        require(handlers[0]["peer_pid"] == file["peer_pid"], "wrong file handler actor")
        ufs = ufs[0]
        require(any(same(r, ufs) and r["kind"] == 4 for r in chain), "missing UFS receive")
        if phase == "held":
            require(not any(same(r, ufs) and r["kind"] in (5, 6, 7) for r in chain),
                    "held UFS dispatched or terminal before cutoff")
            require(not any(same(r, file) and r["kind"] in (6, 7) for r in chain),
                    "held file request terminal")
            for request, actor in [(file, file["pid"]), (ufs, file["peer_pid"])]:
                require(any(r["kind"] == 9 and r["parent_kind"] == 2
                            and r["parent"] == request["id"] and r["pid"] == actor
                            for r in chain), "missing real park at held request")
            require(not any(r["kind"] == 2 and r["op"] == 0x6b for r in chain),
                    "held PREAD returned")
        elif phase == "cancelled":
            terminals = [r for r in chain if same(r, file) and r["kind"] in (6, 7)]
            require(len(terminals) == 1 and terminals[0]["kind"] == 7
                    and terminals[0]["status"] > 0, "missing single cancellation win")
            require(not any(r["kind"] == 2 and r["op"] == 0x6b and r["pid"] == file["pid"]
                            for r in chain),
                    "fabricated syscall return for dead caller")
        else:
            for request in (file, ufs):
                require(sum(same(r, request) and r["kind"] == 6 and r["status"] == 0
                            for r in chain) == 1, "missing unique successful reply")
            block = [r for r in chain if r["kind"] == 18 and r["op"] == 1]
            require(block, "missing actual block read")
            for start in block:
                require(any(r["kind"] == 19 and r["id"] == start["id"]
                            and r["op"] == 1 and r["status"] == 0 and r["seq"] > start["seq"]
                            for r in chain), "missing typed block result")
                require(any(r["kind"] == 3 and r["peer_role"] == 4
                            and r["seq"] > start["seq"] and descends(r, start, chain)
                            for r in chain),
                        "missing downstream disk circuit")
            if phase == "completed":
                require(any(r["kind"] == 2 and r["op"] == 0x6b and r["pid"] == file["pid"]
                            and r["status"] == 0 for r in chain), "missing successful caller PREAD return")
        return file, chain
    raise ValueError(f"{phase}: missing causal file/worker/UFS chain")


def check_matrix(text, reports, smp=1):
    require("dtrace-acceptance: phase=service " in text, "missing live service selection")
    require("dtrace-acceptance: concurrent clients verified" in text, "missing concurrent clients")
    require("dtrace-acceptance: late reply verified" in text, "missing late reply")
    all_records = events(text)
    for index, phase in enumerate(("held", "completed", "service", "cancelled")):
        match = re.search(rf"^dtrace-acceptance: phase={phase} pid=(\d+) foreign=(\d+)$",
                          text, re.MULTILINE)
        require(match, f"missing {phase} marker")
        section = text[match.end():].split("dtrace-acceptance: phase=", 1)[0]
        records = events(section)
        selected, foreign = map(int, match.groups())
        file, chain = storage_chain(records, phase, selected)
        require(index < len(reports) and "health=clean" in reports[index], "unclean phase report")
        rendered = re.search(rf"(?ms)^root={file['root']}\n(.*?)(?=^root=|\Z)", reports[index])
        require(rendered, "host report omitted selected root")
        if phase == "held":
            require(re.search(r"park-observed park_age_at_cut_ns=[1-9][0-9]*", rendered[1]),
                    "host report did not confirm positive held age")
            ufs = next(r for r in chain if r["kind"] == 3 and r["peer_role"] == 2)
            require(f"last boundary: ipc:receive id={ufs['id']}; no reply observed before cutoff"
                    in rendered[1], "held report did not identify deepest UFS boundary")
        elif phase == "completed":
            require("  completed status=0" in rendered[1], "host report did not confirm completion")
        elif phase == "cancelled":
            require("  process-exited status=-9" in rendered[1], "host report hid exited caller")
        if phase == "service":
            require(any(r["kind"] == 3 and r["peer_role"] == 1 and r["pid"] == foreign
                        and r["root"] != file["root"] for r in records), "cross-client root isolation")
            require(not any(r["kind"] == 1 and r["pid"] in (selected, foreign) for r in records),
                    "service capture invented caller syscall")
            require(not any(r["pid"] == foreign for r in chain), "foreign client joined selected root")
            foreign_requests = [r for r in records if r["kind"] == 3 and r["peer_role"] == 1
                                and r["pid"] == foreign]
            require(all(any(r["kind"] == 6 and r["id"] == request["id"]
                            and r["root"] == request["root"] and r["status"] == 0
                            for r in records) for request in foreign_requests),
                    "concurrent foreign request did not independently complete")
        else:
            require(file["pid"] == selected, "wrong selected PID")
            require(not any(r["pid"] == foreign for r in records), "foreign PID leaked into capture")
            require(any(r["kind"] == 1 and r["op"] == 0x6b for r in chain), "missing PREAD root")
        require(all(r["parent"] == 0 or any(node(p) == (r["parent_kind"], r["parent"])
                                         for p in chain) for r in chain),
                "missing or cross-root causal parent")
    if smp > 1:
        require(len({r["cpu"] for r in all_records}) >= 2, "no actual multi-CPU records")


def check_early_boot(text, records):
    begin = text.find("DTR1 BEGIN ")
    init = text.find("process: starting /init")
    plan = text.find("svcd: bootstrap plan:")
    require(0 <= begin < init < plan, "capture must arm before init/bootstrap")
    require(any(r["kind"] == 16 for r in records), "missing boot:armed")
    require(any(r["kind"] == 17 for r in records)
            and any(r["kind"] == 3 and r.get("peer_role") in (1, 2, 3, 4)
                    for r in records), "missing real early storage registration/IPC")


def check_login_budget(arch, elapsed):
    require(elapsed < (5000 if arch == "x86_64" else 10000), f"{arch} login budget: {elapsed}ms")


def decode(out, name, serial, expected=0):
    return command(out, name, [str(ROOT / "target/debug/raven-dtrace"), "report", str(serial)], 5,
                   expected=expected)


def qtest(out, name, source, arch, extra=None, pre=None, initfs=None):
    text = (ROOT / "tests/qtest/cases" / (source + ".toml")).read_text()
    text = re.sub(r'^name = .*$', f'name = "{name}"', text, flags=re.MULTILINE)
    text = re.sub(r'^arch = .*$', f'arch = "{arch}"', text, flags=re.MULTILINE)
    if extra is not None:
        text = re.sub(r'qemu_extra = \[.*?\]', "qemu_extra = " + json.dumps(extra),
                      text, flags=re.DOTALL)
    if pre is not None:
        text = re.sub(r'^pre = .*$', "pre = " + json.dumps(pre), text, flags=re.MULTILINE)
    if initfs is not None:
        text = re.sub(r'^initfs = .*$', "initfs = " + json.dumps(initfs), text, flags=re.MULTILINE)
    case = out / (name + ".toml")
    case.write_text(text)
    # Record the argv actually exec'd by the existing qtest harness, not a reconstruction.
    program = "qemu-system-" + arch
    real = shutil.which(program)
    require(real, "missing " + program)
    wrappers = out / (name + "-bin")
    wrappers.mkdir()
    wrapper = wrappers / program
    argv_path = out / (name + ".qemu-argv.json")
    wrapper.write_text(
        "#!" + sys.executable + "\n"
        "import json, os, sys\n"
        f"with open({str(argv_path)!r}, 'x') as stream:\n"
        f"    json.dump([{real!r}, *sys.argv[1:]], stream, indent=2)\n"
        f"os.execv({real!r}, [{real!r}, *sys.argv[1:]])\n"
    )
    wrapper.chmod(0o755)
    environment = dict(os.environ, PATH=str(wrappers) + os.pathsep + os.environ["PATH"])
    began = time.time()
    try:
        command(out, name, ["cargo", "xtask", "qtest", "--case", str(case), "--arch", arch], 150,
                env=environment)
    finally:
        for extension in (".log", ".json"):
            source = ROOT / "build/qtest" / (name + extension)
            if source.is_file() and source.stat().st_mtime >= began:
                shutil.copyfile(source, out / (name + (".serial.log" if extension == ".log" else ".qtest.json")))
    image = ROOT / "build/qtest" / (name + ".img")
    (out / (name + ".image.json")).write_text(json.dumps({
        "image": str(image), "sha256": sha(image),
    }, indent=2) + "\n")
    return out / (name + ".serial.log")


def run_pager(out):
    for case in ("dtrace-request-pager", "dtrace-request-pager-failed", "dtrace-request-pager-joined"):
        serial = qtest(out, case + "-acceptance", case, "x86_64")
        decoded = decode(out, case + "-report", serial)
        require("health=clean" in decoded, "pager capture is not clean")
        records = events(serial.read_text())
        branches = [r for r in records if r["kind"] == 13]
        endings = [r for r in records if r["kind"] == 14]
        require(any(r["aux"] == 3 for r in branches), "missing owner I/O branch")
        expected = 5 if case.endswith("-failed") else 1
        require(any(r["aux"] == expected for r in endings), "wrong actual pager continuation")
        if case.endswith("-joined"):
            require(any(r["aux"] == 2 for r in branches), "missing real joined fault")
        if expected == 5:
            require(any(r["kind"] == 6 and r["status"] == 0 for r in records),
                    "failed continuation did not follow successful IPC")


def run_fs(out, cell):
    _, arch, topology = cell.split("-")
    smp = 1 if topology == "tcg1" else 4
    extra = ["-smp", str(smp), "-cpu", "host" if topology == "kvm4" else "max"]
    if topology == "kvm4":
        extra += ["-enable-kvm"]
    fixture = f"build/fixtures/dtrace-request-matrix-{arch}"
    extra += ["-drive", f"if=none,id=dtstorage,format=raw,file={fixture}/blockd.img",
              "-device", "virtio-blk-pci,drive=dtstorage,disable-legacy=on"]
    serial = qtest(out, cell, "dtrace-request-storage-matrix", arch, extra=extra,
                   pre=[f"RAVEN_DTRACE_DISK=1 RAVEN_DTRACE_MATRIX=1 RAVEN_DTRACE_OVERFLOW={int(smp == 1)} sh tests/fixtures/dtrace-request/build-storage.sh"],
                   initfs=fixture + "/initfs.img")
    text = serial.read_text()
    reports = []
    for number, capture in enumerate(re.split(r"(?=^DTR1 BEGIN )", text, flags=re.MULTILINE)[1:]):
        frames = "\n".join(line for line in capture.splitlines() if line.startswith("DTR1 ")) + "\n"
        path = out / f"capture-{number}.serial.log"
        path.write_text(frames)
        is_loss = "dtrace-acceptance: overflow" in capture
        reports.append(decode(out, f"capture-{number}-report", path, 3 if is_loss else 0))
    check_matrix(text, reports, smp)
    require(len(reports) >= 4, "missing capture phases")
    if smp == 1:
        require(any("health=lossy" in r and "park_age_at_cut_ns=" not in r for r in reports),
                "missing real overflow/loss-gated diagnosis")
    # Independent decoder negatives on the actual live export, not a model-only trace.
    frames = [line for line in text.splitlines() if line.startswith("DTR1 ")]
    clean = frames[:next(i + 1 for i, line in enumerate(frames) if line.startswith("DTR1 END "))]
    for name, damaged in [("missing-footer", clean[:-1]), ("missing-event", clean[:1] + clean[2:])]:
        path = out / (name + ".serial.log")
        path.write_text("\n".join(damaged) + "\n")
        report = decode(out, name + "-report", path, 3)
        require("park_age_at_cut_ns=" not in report, "damaged transport produced confirmed age")


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("--cell", required=True, choices=CELLS + EXTRA_CELLS)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--image", type=Path, help="already-built release ESP; requires --root-disk")
    parser.add_argument("--root-disk", type=Path, help="pristine UFS disk matching --image")
    args = parser.parse_args(argv)
    if bool(args.image) != bool(args.root_disk):
        parser.error("--image and --root-disk must be supplied together")
    if args.image and not args.cell.startswith("boot-"):
        parser.error("prepared release images are valid only for boot cells")
    out = args.out.resolve()
    require(not out.is_relative_to(ROOT), "evidence must be outside the product tree")
    fresh_output(out)
    metadata = {"cell": args.cell, "result": "FAIL"}
    try:
        metadata["candidate"] = subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True, timeout=5).strip()
        diff = subprocess.check_output(["git", "diff", "HEAD"], cwd=ROOT, timeout=5)
        metadata["diff_sha256"] = hashlib.sha256(diff).hexdigest()
        (out / "candidate.diff").write_bytes(diff)
        metadata["status"] = subprocess.check_output(
            ["git", "status", "--porcelain"], cwd=ROOT, text=True, timeout=5)
        command(out, "host-decoder-build", ["cargo", "build", "-p", "raven-dtrace"], 15)
        if args.cell.startswith("fs-"):
            run_fs(out, args.cell)
        elif args.cell.startswith("pager-"):
            run_pager(out)
        else:
            from release_boot import run_boot
            run_boot(out, args.cell, args.image, args.root_disk)
        metadata["result"] = "PASS"
    except Exception as error:
        metadata["error"] = str(error)
        print(f"acceptance: FAIL: {error}", flush=True)
    finally:
        metadata["artifacts"] = [
            {"path": str(path.relative_to(out)), "sha256": sha(path)}
            for path in sorted(out.rglob("*")) if path.is_file()
        ]
        (out / "result.json").write_text(json.dumps(metadata, indent=2) + "\n")
    print(f"acceptance: {args.cell}: {metadata['result']}", flush=True)
    return 0 if metadata["result"] == "PASS" else 1


if __name__ == "__main__":
    raise SystemExit(main())
