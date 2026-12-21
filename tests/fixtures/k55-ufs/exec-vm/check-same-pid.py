#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

"""Check relationships between E06 resource samples in a saved serial log."""

import argparse
import re
from collections import defaultdict
from pathlib import Path


PHASES = ("first", "overlap", "reopen", "refault")
OWNER_PHASES = ("before", "overlap", "after-overlap", "under-pressure", "after-pressure", "drained")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def fields(line):
    return dict(word.split("=", 1) for word in line.split() if "=" in word)


def numbers(record, *keys):
    return tuple(int(record[key]) for key in keys)


def check(log):
    source = log.read_text().splitlines()
    require("same-pid: file paging, COW and text lifetime ok" in source, "missing guest completion")
    require("init exited (0)" in source, "guest did not exit successfully")

    launches = {}
    sizes = []
    loads = {}
    stacks = {}
    extents = defaultdict(list)
    roots = None
    rx = defaultdict(list)
    launch_rx = defaultdict(list)
    commits = {}
    resident = {}
    launch_residency = {}
    owners = {}
    owner_sample = None
    for line in source:
        if line.startswith("exec-vm: ufs ino="):
            sizes.append(int(fields(line)["size"]))
        elif line.startswith(("same-pid: stage ", "same-pid: file read_bytes=")):
            mode = line.split()[1]
            row = fields(line)
            launches[mode, row["phase"]] = row
        elif line.startswith("e06-load: "):
            row = fields(line)
            loads[row["pid"]] = row
        elif line.startswith("e06-segment: "):
            row = fields(line)
            extents[row["pid"]].append(
                numbers(row, "index", "offset", "vaddr", "filesz", "memsz", "prot")
            )
        elif line.startswith("e06-stack: "):
            row = fields(line)
            stacks[row["pid"]] = row
        elif re.search(r"\be06:?\s+commit pid=", line):
            row = fields(line)
            require(row["pid"] not in commits, "duplicate commit")
            commits[row["pid"]] = int(row["allocations"])
        elif line.startswith("same-pid: overlap roots "):
            row = fields(line)
            roots = (row["first"], row["second"])
            rx.clear()
            resident.clear()
        elif line.startswith("e06-rx: "):
            row = fields(line)
            identity = numbers(row, "object", "seq", "page", "frame")
            if row["pid"] not in launch_residency:
                launch_rx[row["pid"]].append(identity)
            elif roots is not None and owner_sample is None and row["pid"] in roots:
                rx[row["pid"]].append(identity)
        elif line.startswith("e06-resident: "):
            row = fields(line)
            counts = numbers(row, "rx", "private_cow")
            launch_residency.setdefault(row["pid"], counts)
            if roots is not None and owner_sample is None and row["pid"] in roots:
                resident[row["pid"]] = counts
        elif line.startswith("same-pid: owners "):
            row = fields(line)
            key = row["mode"], row["phase"]
            owner_sample = row["pid"]
            owners[key] = {"free_bytes": int(row["free_bytes"])}
        elif owner_sample is not None and re.search(r"\bvfsd:?\s+refs seq=", line):
            row = fields(line)
            owners[key].update((name, int(row[name])) for name in ("opens", "leases", "held"))
        elif owner_sample is not None and line.startswith("e06-owners: "):
            row = fields(line)
            if row["pid"] == owner_sample:
                owners[key].update((name, int(value)) for name, value in row.items() if name != "pid")
                owner_sample = None

    for phase in PHASES:
        stage = launches["stage", phase]
        held = launches["file", phase]
        stage_load = loads[stage["pid"]]
        held_load = loads[held["pid"]]
        require(stage_load["mode"] == "stage" and held_load["mode"] == "file", f"{phase}: load mode")
        require(extents[stage["pid"]] and extents[stage["pid"]] == extents[held["pid"]],
                f"{phase}: mismatched ELF extents")
        image_bytes, staged, stage_rx = numbers(stage_load, "image_bytes", "staged", "eager_rx")
        size, file_staged, metadata, tails, file_rx = numbers(
            held_load, "image_bytes", "staged", "metadata", "file_tail_bytes", "eager_rx"
        )
        extent = max(offset + filesz for _, offset, _, filesz, _, _ in extents[stage["pid"]])
        require(sizes == [size, size] and extent <= size and
                image_bytes == staged == extent == int(stage["read_bytes"]) and
                file_staged == 0 and 0 < metadata <= 65536,
                f"{phase}: incorrect image accounting")
        require(metadata + tails < size and file_rx < stage_rx, f"{phase}: held image copied eagerly")
        require(metadata + tails == int(held["read_bytes"]), f"{phase}: unaccounted file reads")
        require(launch_residency[stage["pid"]] == (0, 0), f"{phase}: staged image has managed leaves")
        require(launch_residency[held["pid"]] == (1, 1) and len(launch_rx[held["pid"]]) == 1,
                f"{phase}: expected one resident RX page and one private data page")
        for sample in (stage, held):
            require(commits[sample["pid"]] == 0, f"{phase}: allocation during retirement")
            result, capacity, used, margin = numbers(
                stacks[sample["pid"]], "result", "capacity", "high_water", "margin"
            )
            require(result == 0 and used > 0 and margin > 0 and used + margin == capacity,
                    f"{phase}: incomplete stack watermark")
        major = int(held["major"])
        require((major > 0) == (phase in ("first", "refault")), f"{phase}: held cache disposition")
        print(f"{phase}: staged/held logical bytes {stage['read_bytes']}/{held['read_bytes']}; "
              f"block bytes {stage['block_bytes']}/{held['block_bytes']}; "
              f"RSS {stage['rss']}/{held['rss']}")

    expected_roots = launches["file", "first"]["pid"], launches["file", "overlap"]["pid"]
    require(roots == expected_roots and roots[0] != roots[1], "overlap lacks two live roots")
    a, b = roots
    for pid in roots:
        rx_count, private_cow = resident[pid]
        require(rx_count > 0 and rx_count == len(rx[pid]) and private_cow > 0,
                f"pid {pid}: incomplete RX or COW sample")
    require(set(rx[a]) == set(rx[b]), "live RX mappings differ in object, generation, page or frame")
    reopened = launches["file", "reopen"]["pid"]
    require(rx[a] == launch_rx[a] == launch_rx[b] == launch_rx[reopened],
            "reopen lost the resident RX page")
    print(f"overlap: {len(rx[a])} shared resident RX frames with private COW in both roots")

    for mode in ("stage", "file"):
        for phase in OWNER_PHASES:
            row = owners[mode, phase]
            numbers(row, "free_bytes", "handles", "opens", "leases", "held", "grants",
                    "backings", "clients", "active", "queued", "closes", "donations", "captures",
                    "pages")
        before, drained = (owners[mode, phase] for phase in ("before", "drained"))
        for key in before.keys() - {"free_bytes"}:
            require(before[key] == drained[key], f"{mode}: {key} did not return to baseline")
        if mode == "file":
            live = owners[mode, "overlap"]
            require(live["leases"] > before["leases"] and live["grants"] > before["grants"],
                    "overlap: missing leases or grants")
            require(owners[mode, "after-overlap"]["backings"] > before["backings"] and
                    owners[mode, "after-pressure"]["backings"] == before["backings"],
                    "expected an inactive backing reclaimed under pressure")
        require(owners[mode, "under-pressure"]["free_bytes"] <
                owners[mode, "after-pressure"]["free_bytes"], f"{mode}: no pressure/release boundary")
        deltas = " ".join(f"{key}={drained[key] - value:+d}" for key, value in before.items())
        print(f"{mode}: sampled drained-minus-before deltas {deltas}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("serial", type=Path)
    args = parser.parse_args()
    try:
        check(args.serial)
    except (OSError, KeyError, ValueError) as error:
        parser.exit(1, f"{args.serial}: {error}\n")


if __name__ == "__main__":
    main()
