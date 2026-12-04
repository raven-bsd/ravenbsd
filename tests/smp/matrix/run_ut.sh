#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Host-side unit test for tests/smp/matrix/run.sh (S85 umbrella matrix).
#
# The real harness is copied into a scratch tree whose cargo, subsystem runners and firmware
# tools are stubs. The test asserts the exact cell order and mode mapping, the stop-on-first-
# failure record, the --no-build propagation and the invocation refusals, without building or
# booting anything.
#
# Run: timeout 30 sh tests/smp/matrix/run_ut.sh

set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd -P)
HARNESS="$ROOT/tests/smp/matrix/run.sh"

fail() {
    echo "smp-matrix-ut: FAIL $*" >&2
    exit 1
}

[ -f "$HARNESS" ] || fail "missing harness $HARNESS"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

mkdir -p "$tmp/bin" "$tmp/tests/smp/matrix" "$tmp/tests/smp/memory" \
    "$tmp/tests/smp/ipc" "$tmp/tests/smp/sched"
cp "$HARNESS" "$tmp/tests/smp/matrix/run.sh"

# cargo stub: record the invocation, fail only when the requested case matches the test's
# controlled failure marker, otherwise succeed like a passing qtest.
cat > "$tmp/bin/cargo" <<'STUB'
#!/bin/sh
printf 'cargo %s\n' "$*" >> "$S85_TEST_CALLS"
case "$S85_TEST_FAIL_MATCH" in
    '') ;;
    *)
        case "$*" in
            *"$S85_TEST_FAIL_MATCH"*) exit 1 ;;
        esac
        ;;
esac
exit 0
STUB

mk_child_stub() {
    cat > "$1" <<'STUB'
#!/bin/sh
printf '%s %s\n' "$0" "$*" >> "$S85_TEST_CALLS"
case "$S85_TEST_FAIL_MATCH" in
    '') ;;
    *)
        case "$*" in
            *"$S85_TEST_FAIL_MATCH"*) exit 1 ;;
        esac
        ;;
esac
exit 0
STUB
    chmod +x "$1"
}

mk_child_stub "$tmp/tests/smp/memory/run.sh"
mk_child_stub "$tmp/tests/smp/ipc/run.sh"
mk_child_stub "$tmp/tests/smp/sched/run.sh"
chmod +x "$tmp/bin/cargo"

export S85_TEST_CALLS="$tmp/calls.log"
export S85_TEST_FAIL_MATCH=
: > "$S85_TEST_CALLS"

rows() {
    count=$(wc -l < "$1" | tr -d ' ')
    [ "$count" -ge 1 ] || fail "empty results file $1"
    echo $((count - 1))
}

cell_column() {
    cut -f2 "$1" | tail -n +2 | tr '\n' ' ' | sed 's/ $//'
}

# --- tcg4: eight cells in order, TCG case names, no KVM suffix -------------------------------
: > "$S85_TEST_CALLS"
if ! PATH="$tmp/bin:$PATH" sh "$tmp/tests/smp/matrix/run.sh" --mode tcg4 --out "$tmp/out-tcg4" \
    > "$tmp/tcg4.out" 2>&1; then
    fail "tcg4 matrix exited nonzero: $(cat "$tmp/tcg4.out")"
fi
[ -f "$tmp/out-tcg4/results.tsv" ] || fail "missing tcg4 results.tsv"
[ "$(rows "$tmp/out-tcg4/results.tsv")" -eq 8 ] ||
    fail "expected 8 tcg4 cells, got $(rows "$tmp/out-tcg4/results.tsv")"
[ "$(cell_column "$tmp/out-tcg4/results.tsv")" = "lock-time memory ipc libc-threads libc-concurrency posix-fs-smp sched shootdown" ] ||
    fail "unexpected tcg4 cell order: $(cell_column "$tmp/out-tcg4/results.tsv")"
grep -q 'qtest --case tests/smp/lock-time/lock-time-tcg.toml' "$S85_TEST_CALLS" ||
    fail "tcg4 lock-time did not select lock-time-tcg.toml"
grep -q 'memory/run.sh tcg --iterations 50 --timebox 600$' "$S85_TEST_CALLS" ||
    fail "tcg4 memory did not select the tcg 50-iteration cell"
grep -q 'ipc/run.sh tcg 4$' "$S85_TEST_CALLS" ||
    fail "tcg4 ipc did not select the tcg 4-CPU cell"
grep -q 'sched/run.sh smp1 --iterations 5$' "$S85_TEST_CALLS" ||
    fail "tcg4 sched did not select the smp1 5-boot cell"
grep -q 'qtest --case libc-threads ' "$S85_TEST_CALLS" ||
    fail "tcg4 libc-threads selected a KVM case"
grep -q 'qtest --case tests/smp/shootdown/ack-order.toml' "$S85_TEST_CALLS" ||
    fail "tcg4 did not run the S209 ack-order case"
grep -q 'smp-matrix: PASSED cells=8 modes=tcg4' "$tmp/tcg4.out" ||
    fail "tcg4 summary is not a clean pass"
grep -q '^mode	cell	rc	duration_ms	log$' "$tmp/out-tcg4/results.tsv" ||
    fail "results.tsv header is not the documented shape"

# --- kvm2: seven cells, KVM case suffix, no TCG-only shootdown ------------------------------
: > "$S85_TEST_CALLS"
if ! PATH="$tmp/bin:$PATH" sh "$tmp/tests/smp/matrix/run.sh" --mode kvm2 --out "$tmp/out-kvm2" \
    > "$tmp/kvm2.out" 2>&1; then
    fail "kvm2 matrix exited nonzero: $(cat "$tmp/kvm2.out")"
fi
[ "$(rows "$tmp/out-kvm2/results.tsv")" -eq 7 ] ||
    fail "expected 7 kvm2 cells, got $(rows "$tmp/out-kvm2/results.tsv")"
[ "$(cell_column "$tmp/out-kvm2/results.tsv")" = "lock-time memory ipc libc-threads libc-concurrency posix-fs-smp sched" ] ||
    fail "unexpected kvm2 cell order: $(cell_column "$tmp/out-kvm2/results.tsv")"
grep -q 'qtest --case tests/smp/lock-time/lock-time-kvm2.toml' "$S85_TEST_CALLS" ||
    fail "kvm2 lock-time did not select lock-time-kvm2.toml"
grep -q 'memory/run.sh kvm2 --iterations 50 --timebox 600$' "$S85_TEST_CALLS" ||
    fail "kvm2 memory did not select the kvm2 cell"
grep -q 'ipc/run.sh kvm 2$' "$S85_TEST_CALLS" ||
    fail "kvm2 ipc did not select the KVM 2-CPU cell"
grep -q 'qtest --case libc-threads-kvm2' "$S85_TEST_CALLS" ||
    fail "kvm2 libc-threads did not select the kvm2 case"
grep -q 'qtest --case smp-libc-concurrency-kvm2' "$S85_TEST_CALLS" ||
    fail "kvm2 libc-concurrency did not select the kvm2 case"
grep -q 'qtest --case posix-fs-smp-kvm2' "$S85_TEST_CALLS" ||
    fail "kvm2 posix-fs-smp did not select the kvm2 case"
grep -q 'sched/run.sh kvm2 --iterations 5$' "$S85_TEST_CALLS" ||
    fail "kvm2 sched did not select the kvm2 cell"
if grep -q 'shootdown' "$S85_TEST_CALLS"; then
    fail "kvm2 must not run the TCG-only shootdown case"
fi

# --- failure: the matrix stops on the first failing cell and preserves it --------------------
: > "$S85_TEST_CALLS"
if PATH="$tmp/bin:$PATH" S85_TEST_FAIL_MATCH=smp-libc-concurrency \
    sh "$tmp/tests/smp/matrix/run.sh" --mode tcg4 --out "$tmp/out-fail" > "$tmp/fail.out" 2>&1; then
    fail "a failing cell must make the matrix exit nonzero"
fi
[ -f "$tmp/out-fail/FAILED" ] || fail "missing FAILED record"
grep -q 'cell=libc-concurrency' "$tmp/out-fail/FAILED" ||
    fail "FAILED does not name the failing cell: $(cat "$tmp/out-fail/FAILED")"
[ "$(rows "$tmp/out-fail/results.tsv")" -eq 5 ] ||
    fail "matrix did not stop after the first failure (rows=$(rows "$tmp/out-fail/results.tsv"))"
grep -q 'smp-matrix: FAILED cells=5 passed=4' "$tmp/fail.out" ||
    fail "failure summary is not the documented shape: $(tail -n 1 "$tmp/fail.out")"

# --- --no-build is forwarded to the memory cell only ----------------------------------------
: > "$S85_TEST_CALLS"
if ! PATH="$tmp/bin:$PATH" sh "$tmp/tests/smp/matrix/run.sh" --mode tcg4 --no-build \
    --out "$tmp/out-nobuild" > "$tmp/nobuild.out" 2>&1; then
    fail "no-build matrix exited nonzero: $(cat "$tmp/nobuild.out")"
fi
grep -q 'memory/run.sh tcg --iterations 50 --timebox 600 --no-build$' "$S85_TEST_CALLS" ||
    fail "--no-build was not forwarded to the memory cell"
if grep -q 'ipc/run.sh tcg 4 --no-build' "$S85_TEST_CALLS"; then
    fail "--no-build leaked into a non-memory cell"
fi

# --- comma-separated modes ------------------------------------------------------------------
: > "$S85_TEST_CALLS"
if ! PATH="$tmp/bin:$PATH" sh "$tmp/tests/smp/matrix/run.sh" --mode kvm2,kvm4 \
    --out "$tmp/out-both" > "$tmp/both.out" 2>&1; then
    fail "multi-mode matrix exited nonzero: $(cat "$tmp/both.out")"
fi
[ "$(rows "$tmp/out-both/results.tsv")" -eq 14 ] ||
    fail "expected 14 rows for kvm2,kvm4, got $(rows "$tmp/out-both/results.tsv")"

# --- --cell selects one cell; an unknown cell is refused ------------------------------------
: > "$S85_TEST_CALLS"
if ! PATH="$tmp/bin:$PATH" sh "$tmp/tests/smp/matrix/run.sh" --mode kvm4 --cell memory \
    --out "$tmp/out-cell" > "$tmp/cell.out" 2>&1; then
    fail "single-cell matrix exited nonzero: $(cat "$tmp/cell.out")"
fi
[ "$(rows "$tmp/out-cell/results.tsv")" -eq 1 ] ||
    fail "expected one --cell row, got $(rows "$tmp/out-cell/results.tsv")"
[ "$(cell_column "$tmp/out-cell/results.tsv")" = "memory" ] ||
    fail "unexpected --cell selection: $(cell_column "$tmp/out-cell/results.tsv")"
grep -q 'memory/run.sh kvm4 --iterations 50 --timebox 600$' "$S85_TEST_CALLS" ||
    fail "--cell memory did not select the kvm4 memory cell"

if PATH="$tmp/bin:$PATH" sh "$tmp/tests/smp/matrix/run.sh" --cell bogus \
    > "$tmp/bad-cell.out" 2>&1; then
    fail "unknown cell must be refused"
fi
grep -q 'unknown cell bogus' "$tmp/bad-cell.out" || fail "unknown cell has no diagnostic"

# --- refusals -------------------------------------------------------------------------------
if PATH="$tmp/bin:$PATH" sh "$tmp/tests/smp/matrix/run.sh" --mode bogus \
    > "$tmp/bad-mode.out" 2>&1; then
    fail "unknown mode must be refused"
fi
grep -q 'unknown mode bogus' "$tmp/bad-mode.out" || fail "unknown mode has no diagnostic"

if PATH="$tmp/bin:$PATH" sh "$tmp/tests/smp/matrix/run.sh" --bogus \
    > "$tmp/bad-option.out" 2>&1; then
    fail "unknown option must be refused"
fi
grep -q 'unknown argument: --bogus' "$tmp/bad-option.out" ||
    fail "unknown option has no diagnostic"

echo "smp-matrix-ut: PASS 24"
