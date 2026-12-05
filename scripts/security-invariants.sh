#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S866 security-invariant runner. The matrix maps the kernel-audit findings F01-F05, F07 and F10
# plus the entropy fail-closed (S866-R02) and capture-isolation (S866-R02) checks to the tests that
# can select them on the current tree.
#
# Host rows are the default (`--all`, `--host`): they run the host unit suites and the focused
# `tests/security/entropy` contract. QEMU rows (`--qemu`) build and boot the shipped fixtures; they
# are separate because each one takes minutes and needs /dev/kvm. `--list` prints the matrix
# without running anything.
#
# Every executed row writes its log and its SHA-256 into the artifact directory, so a report can
# bind the claim to a durable file. The script exits nonzero if any executed row fails; a
# deferred row is never counted as MET.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
cd "$root"

mode=all
artifacts=build/security-invariants
rows_file=
fail=0

usage() {
    cat >&2 <<'EOF'
usage: sh scripts/security-invariants.sh [--all|--host|--qemu|--list] [--artifacts DIR]
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --all) mode=all; shift ;;
        --host) mode=host; shift ;;
        --qemu) mode=qemu; shift ;;
        --list) mode=list; shift ;;
        --artifacts)
            [ "$#" -ge 2 ] || { usage; exit 2; }
            artifacts=$2
            shift 2
            ;;
        *)
            usage
            exit 2
            ;;
    esac
done

run_kind=$mode
if [ "$mode" = all ]; then
    run_kind=host
fi

mkdir -p "$artifacts"
rows_file=$artifacts/rows.tsv
: > "$rows_file"
: > "$artifacts/SHA256SUMS"

# Emit and (for a matching kind) execute one matrix row.
#
# The row table is the single source for `--list` and for both run modes, so a row cannot drift
# between the printed matrix and the executed command.
row() {
    id=$1
    requirement=$2
    kind=$3
    shift 3
    command=$*

    if [ "$mode" = list ]; then
        printf '%s\t%s\t%s\t%s\n' "$id" "$requirement" "$kind" "$command"
        return
    fi
    if [ "$kind" != "$run_kind" ]; then
        printf '%s\t%s\t%s\tDEFERRED\t-\t%s\t-\t-\n' "$id" "$requirement" "$kind" "$command" >> "$rows_file"
        return
    fi

    log=$artifacts/$id.log
    printf 'security-invariants: %s %s %s\n' "$id" "$requirement" "$command"
    if "$@" > "$log" 2>&1; then
        rc=0
    else
        rc=$?
        fail=1
    fi
    sha=$(sha256sum "$log" | awk '{print $1}')
    printf '%s  %s\n' "$sha" "$log" >> "$artifacts/SHA256SUMS"
    if [ "$rc" -eq 0 ]; then
        printf '%s\t%s\t%s\tMET\t%s\t%s\t%s\t%s\n' \
            "$id" "$requirement" "$kind" "$rc" "$command" "$log" "$sha" >> "$rows_file"
        printf 'security-invariants: %s MET\n' "$id"
    else
        printf '%s\t%s\t%s\tFAIL\t%s\t%s\t%s\t%s\n' \
            "$id" "$requirement" "$kind" "$rc" "$command" "$log" "$sha" >> "$rows_file"
        printf 'security-invariants: %s FAIL exit=%s\n' "$id" "$rc" >&2
        tail -n 15 "$log" >&2 || true
    fi
}

rows() {
    # F01: weak randomness cannot reach a security-sensitive caller. The host suite covers the
    # donor construction, seed refusal, rekey, wipe and fork rule.
    row F01 S866-R01 host cargo nextest run -p raven-entropy --status-level=fail --no-fail-fast
    # F02: the spawn stack and auxiliary vector carry the final identity contract.
    row F02 S866-R01 host cargo nextest run -p raven-spawn --status-level=fail --no-fail-fast
    # F03: no runnable thread is refused a queue slot at the capacity boundary.
    row F03 S866-R01 host cargo nextest run -p raven-sched-core --status-level=fail --no-fail-fast
    # F05: a completed ancestor revoke binds a descendant derived before or after publication.
    row F05 S866-R01 host cargo nextest run -p raven-handles --status-level=fail --no-fail-fast
    # F10: the thread admission bound is the stack-cache bound and the boundary rows prove it.
    row F10 S866-R01 host cargo nextest run -p raven-sched-core -E 'test(runqueue_)'
    # S866-R02: the fail-closed rows: an unseeded, weak-only or jitter-fed pool serves nothing.
    row ENTROPY S866-R02 host cargo nextest run -p raven-entropy -E 'test(r02_) or test(r06_) or test(s790_)'
    # S866-R02: the focused host contract under tests/security, independent of the crate suite.
    row CONTRACT S866-R02 host cargo nextest run --manifest-path tests/security/entropy/Cargo.toml

    # QEMU rows. F02 and F07 select the shipped fixtures; the audit report records the stale
    # expectation when the shipped case is red while the invariant it asserts is green.
    row F01Q S866-R01 qemu cargo xtask qtest --case random-at-random --arch x86_64
    row F02Q S866-R01 qemu cargo xtask qtest --case setuid --arch x86_64
    row F04 S866-R01 qemu cargo xtask qtest --case scheme-publisher --arch x86_64
    row F07 S866-R01 qemu cargo xtask qtest --case capability --arch x86_64
    row F10Q S866-R01 qemu sh tests/smp/stack/run.sh kvm4 --iterations 1
    row ENTROPYQ S866-R02 qemu cargo xtask qtest --case entropy-getrandom-none --arch x86_64
    row ENTROPYQ2 S866-R02 qemu cargo xtask qtest --case entropy-getrandom-qualified --arch x86_64
    row CAPTURE S866-R02 qemu cargo xtask qtest --case capture-integrity-x86_64-smp4 --arch x86_64
}

rows

if [ "$mode" = list ]; then
    exit 0
fi

if [ "$mode" = all ] || [ "$mode" = host ]; then
    printf 'security-invariants: host matrix complete; QEMU rows deferred to --qemu\n'
fi

if [ "$fail" -ne 0 ]; then
    printf 'security-invariants: FAILED (see %s)\n' "$rows_file" >&2
    exit 1
fi
printf 'security-invariants: PASSED (%s)\n' "$rows_file"
