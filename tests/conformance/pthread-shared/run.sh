#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S960 process-shared synchronization and cancellation gate.  The shared barrier executes the
# production algorithm on real host threads (tests/pthread_shared.rs); the unit rows pin the
# exact ENOTSUP classification for shared spinlock/condvar and the cancellation/cleanup matrix.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

echo "pthread-shared: host-conformance"
cargo nextest run -p raven-libc-thread --test pthread_shared --no-fail-fast

echo "pthread-shared: barrier-and-cancel rows"
cargo nextest run -p raven-libc-thread --lib --no-fail-fast \
    -E 'test(a_shared_barrier_round_returns_serial) | test(destroying_a_shared_barrier_with_an_arrival_is_ebusy) | test(cancellation_runs_cleanup_and_exits_with_pthread_canceled) | test(asynchronous_cancellation_acts_at_the_state_change)'

echo "pthread-shared: mutex owner identity"
cargo nextest run -p raven-libc-thread --lib --no-fail-fast \
    -E 'test(shared_recursive_mutex_rejects_a_foreign_owner) | test(shared_mutex_owner_changes_after_the_fork_child_gets_a_new_tid) | test(a_kernel_global_tid_is_the_owner_word)'

echo "pthread-shared: cancellation matrix"
cargo nextest run -p raven-libc-platform --lib --no-fail-fast \
    -E 'test(shared_target_cancellation_matrix) | test(cancellation_points_include_the_posix_set)'

echo "pthread-shared: PASS"
