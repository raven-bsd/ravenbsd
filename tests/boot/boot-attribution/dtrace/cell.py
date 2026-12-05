#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Run one S804 aarch64 cell: N boots, capture, validator and phase attribution.

The cell is trace-on (the prepared collector image) or trace-off (the stock release
image). Each run is a foreground command with a proportional `timeout` cap. The
summary keeps a FAIL boot as a measured row; only an invalid trace contract or an
infrastructure failure makes the cell exit nonzero.
"""

import argparse
import json
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
PARENT = os.path.dirname(HERE)


def parse_args(argv):
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--cell", required=True, choices=["on", "off"])
    parser.add_argument("--smp", type=int, required=True)
    parser.add_argument("--runs", type=int, required=True)
    parser.add_argument("--image", required=True)
    parser.add_argument("--evidence", required=True)
    parser.add_argument("--timeout", type=float, required=True)
    parser.add_argument("--vars", required=True)
    parser.add_argument("qemu", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)
    if args.qemu and args.qemu[0] == "--":
        args.qemu = args.qemu[1:]
    if not args.qemu:
        parser.error("missing QEMU argv after --")
    return args


def environment():
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    return env


def run_command(command, cap, stdout_path):
    try:
        result = subprocess.run(
            ["timeout", str(cap)] + command,
            capture_output=True,
            text=True,
            timeout=cap + 15,
            env=environment(),
        )
    except subprocess.TimeoutExpired:
        with open(stdout_path, "w", encoding="utf-8") as handle:
            handle.write("timeout: %s\n" % " ".join(command))
        return 124
    with open(stdout_path, "w", encoding="utf-8") as handle:
        handle.write(result.stdout)
        handle.write(result.stderr)
    return result.returncode


def parse_json(command, cap):
    result = subprocess.run(
        ["timeout", str(cap)] + command,
        capture_output=True,
        text=True,
        timeout=cap + 15,
        env=environment(),
    )
    try:
        return json.loads(result.stdout), None
    except json.JSONDecodeError as error:
        return None, result.stderr.strip() or str(error)


def phase_values(phase):
    phases = {row["phase"]: row["time_ns"] for row in phase.get("phases", [])}
    loader = phases.get("loader")
    auth = phases.get("auth_prompt")
    prompt = phases.get("prompt")
    login_ms = "na" if loader is None or auth is None else str(int((auth - loader) // 1_000_000))
    prompt_ms = "na" if loader is None or prompt is None else str(int((prompt - loader) // 1_000_000))
    return phase.get("boot", "FAIL"), login_ms, prompt_ms


def main(argv):
    args = parse_args(argv)
    out = os.path.join(args.evidence, "aarch64-%s-smp%d" % (args.cell, args.smp))
    os.makedirs(out, exist_ok=True)
    summary_path = os.path.join(out, "summary.tsv")
    summary = open(summary_path, "w", encoding="utf-8")
    summary.write(
        "run\tcell\tboot\tchain\tlast_completed\tfirst_missing\tlogin_ms\tprompt_ms\t"
        "target\tlogin_pid\tbrush_pid\tlast_syscall\tentries\treturns\tdropped\ttranscript\n"
    )
    failed = 0
    for run in range(1, args.runs + 1):
        log = os.path.join(out, "run-%d.log" % run)
        transcript = os.path.join(out, "run-%d.transcript.jsonl" % run)
        vars_run = os.path.join(out, "vars-%d.fd" % run)
        shutil.copy(args.vars, vars_run)
        qemu = [item.replace("@VARS@", vars_run).replace("@IMAGE@", args.image) for item in args.qemu]
        measure = [
            sys.executable,
            os.path.join(HERE, "measure_s804.py"),
            "--log",
            log,
            "--transcript",
            transcript,
            "--timeout",
            str(args.timeout),
        ]
        if args.cell == "on":
            measure += [
                "--require",
                "s804-collector: armed",
                "--stop",
                "s804-collector: done",
            ]
        measure_log = os.path.join(out, "run-%d.measure.log" % run)
        code = run_command(measure + ["--"] + qemu, int(args.timeout) + 20, measure_log)
        if code != 0:
            print("s804-cell: run=%d measure exit=%d log=%s" % (run, code, measure_log), file=sys.stderr)
            failed += 2
            continue

        phase, phase_error = parse_json(
            [
                sys.executable,
                os.path.join(PARENT, "attribution.py"),
                "--transcript",
                transcript,
                "--json",
            ],
            30,
        )
        if phase is None:
            print("s804-cell: run=%d attribution failed: %s" % (run, phase_error), file=sys.stderr)
            failed += 1
            continue
        boot, login_ms, prompt_ms = phase_values(phase)
        with open(os.path.join(out, "run-%d.attribution.json" % run), "w", encoding="utf-8") as handle:
            json.dump(phase, handle, indent=2, sort_keys=True)

        chain = None
        if args.cell == "on":
            chain, chain_error = parse_json(
                [
                    sys.executable,
                    os.path.join(HERE, "chain.py"),
                    "--transcript",
                    transcript,
                    "--json",
                ],
                30,
            )
            if chain is None:
                print("s804-cell: run=%d chain failed: %s" % (run, chain_error), file=sys.stderr)
                failed += 1
                continue
            with open(os.path.join(out, "run-%d.chain.json" % run), "w", encoding="utf-8") as handle:
                json.dump(chain, handle, indent=2, sort_keys=True)
            if chain["verdict"] != "PASS":
                print("s804-cell: run=%d chain verdict FAIL" % run, file=sys.stderr)
                failed += 1

        last_completed = phase["last_completed"]["phase"] or "none"
        first_missing = phase["first_missing"]["reason"]
        dropped = "na"
        target = login_pid = brush_pid = last_syscall = entries = returns = verdict = "na"
        if chain is not None:
            verdict = chain["verdict"]
            target = str(chain["target"])
            login_pid = str(chain["login_pid"])
            brush_pid = str(chain["brush_pid"])
            last = chain["chain"]["last_operation"]
            last_syscall = "none" if last is None else "%s:seq%d" % (last["name"], last["seq"])
            entries = str(chain["counts"]["entries"])
            returns = str(chain["counts"]["returns"])
            first_missing = chain["chain"]["first_missing"]
            with open(transcript, "r", encoding="utf-8", errors="replace") as handle:
                for line in handle:
                    if '"s804-collector: ring ' in line:
                        dropped = line.split("dropped=")[-1].split(" ")[0].strip()
        summary.write(
            "%d\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n"
            % (
                run,
                args.cell,
                boot,
                verdict,
                last_completed,
                first_missing,
                login_ms,
                prompt_ms,
                target,
                login_pid,
                brush_pid,
                last_syscall,
                entries,
                returns,
                dropped,
                transcript,
            )
        )
        print(
            "s804-cell: cell=%s smp=%d run=%d boot=%s chain=%s login_ms=%s prompt_ms=%s dropped=%s"
            % (args.cell, args.smp, run, boot, verdict, login_ms, prompt_ms, dropped)
        )
    summary.close()
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
