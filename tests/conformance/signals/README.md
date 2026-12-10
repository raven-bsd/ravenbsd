<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->
# Signal inheritance and error matrix (S959)

`run.sh` builds `tests/qtest/fixtures/signal-matrix/signal-matrix.c` against ravenlibc and boots
it as the initfs `/init` through the `signal-matrix` qtest case. One probe runs the normal rows,
then the controlled mutation sections, then exits red if a gate row failed or a mutation was not
caught. The serial log carries one `CONFORM signals row=<name>` line per cell.

## Rows

| Row | Contract asserted |
|---|---|
| `fork-handler` | a forked child inherits the caught disposition |
| `fork-mask` | a forked child inherits the blocked mask |
| `fork-pending` | pending signals are not inherited by the child; the parent keeps its pending signal |
| `fork-altstack` | a forked child inherits the registered alternate stack |
| `exec-dispositions` | exec resets caught handlers to `SIG_DFL`, keeps `SIG_IGN`, keeps the mask and disables the alternate stack |
| `spawn-mask` | the `posix_spawn` child inherits the caller/attribute mask (S970) |
| `spawn-ignore` | the child inherits the parent's ignored dispositions (S970) |
| `spawn-setsigmask` | `POSIX_SPAWN_SETSIGMASK` replaces the child mask (S970) |
| `spawn-setsigdef` | `POSIX_SPAWN_SETSIGDEF` resets its signals to `SIG_DFL` (S970) |
| `disposition-caught` | `raise` runs the installed handler |
| `disposition-ignore` | an ignored signal is discarded and stays out of the pending set |
| `disposition-default` | the default action terminates with the exact signal status |
| `mask-roundtrip` | block/query/restore, invalid `how` is `EINVAL`, `SIGKILL` is never blocked |
| `pending-blocked` | a blocked raised signal is pending and is delivered when unblocked |
| `altstack-errors` | set/query/disable, undersize is `ENOMEM`, `SS_ONSTACK` input is `EINVAL` |
| `invalid-sigaction` | signal 0 and 1000, `SIGKILL`/`SIGSTOP` handler installs are `EINVAL` |
| `invalid-sigset` | `sigaddset`/`sigdelset`/`sigismember` reject 0, -1 and out-of-range with `EINVAL` |
| `sigchld-handler` | the `SIGCHLD` handler runs when a child is reaped |
| `sigchld-blocked` | a blocked `SIGCHLD` stays pending across `wait` and runs on unblock |

The four `spawn-*` cells are still printed by the S959 probe under `CONFORM signals external`.
Before S970 they were the named child `S960-LIBC-SPAWN-SIGNAL` and reported `FAIL`: the S940
launch boundary published the `AT_RAVEN_SIGMASK`/`AT_RAVEN_SIGDEFAULT`/`AT_RAVEN_SIGIGNORE`
auxiliary pairs, but the child start path did not consume them. S970 applies the page after the
startup fdmap in `libc/ravenlibc/crates/raven-libc/src/start.rs`, so the same probe cells now
report `PASS`. `signal-matrix-live.toml` is the S970 gate that requires those four PASS rows;
the older `tests/qtest/cases/signal-matrix.toml` is the S959 record and still encodes the
pre-fix `FAIL` expectations.

## Donor map

| Topic | Donor | Existing Raven code | Decision |
|---|---|---|---|
| dispossession inheritance, `execsigs`, `SIGCHLD` | FreeBSD `sys/kern/kern_sig.c` `kern_sigaction`/`execsigs`, `sys/kern/kern_exec.c` `execsigs` call at `133344405f532bd54ff3629a77d4c4e062f01fdb` (BSD-3-Clause) | kernel sigacts + libc disposition mirror | assert the donor outcomes; no donor expression copied |
| signal-set operations and invalid numbers | FreeBSD `lib/libc/gen/sigsetops.c` `sigaddset`/`sigdelset`/`sigismember` (BSD-3-Clause) | `raven-libc-signal::SigSet`, `raven-libc/src/signal/*` | port the range/error contract |
| `posix_spawn` signal attributes | FreeBSD `lib/libc/gen/posix_spawn.c` `process_spawnattr` (BSD-2-Clause) | `raven-libc-proc` native launch and libc start | assert the observable child state; the attribute carrier is S940 |
| masks, pending, alternate stack | POSIX.1-2024 `sigprocmask`, `sigpending`, `sigaltstack`; FreeBSD `sys/kern/kern_sig.c` `kern_sigaltstack` | kernel thread signal state and libc wrappers | assert the exact errno and state |

No CDDL or GPL code is read or copied for this matrix. The probe is test-only.
