<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->
# S960 process-shared synchronization and cancellation

`run.sh` is the ticket gate. It exercises the production shared barrier algorithm on real host
threads through the host kernel seam, the exact refusal classification, and the cancellation
matrix. No C/C++ source is involved.

| Object | Shared contract | Evidence |
|---|---|---|
| mutex | accepted when PG-4 shared futex keys exist; inline 40-byte object | `pthread_shared::shared_mutex_and_rwlock_attributes_are_accepted`, `mutex_ut` |
| shared recursive mutex owner | the owner word is the PG-2 system-wide tid; a foreign participant with the same process-local number is `EBUSY`, and a fork child gets a fresh identity | `mutex_ut::shared_recursive_mutex_rejects_a_foreign_owner`, `mutex_ut::shared_mutex_owner_changes_after_the_fork_child_gets_a_new_tid`, `mutex_ut::a_kernel_global_tid_is_the_owner_word` |
| condvar | `ENOTSUP` at `pthread_condattr_setpshared`; musl waiter nodes are private-stack objects | `pthread_shared::shared_spinlock_and_condvar_are_exact_enotsup`, `cond_ut` |
| rwlock | accepted when PG-4 exists; inline 56-byte object, shared VMA futex key | `pthread_shared::shared_mutex_and_rwlock_attributes_are_accepted` |
| spinlock | `ENOTSUP`; `pthread_spinlock_t` is an opaque pointer and Raven has no off-page shared allocator | `pthread_shared::shared_spinlock_and_condvar_are_exact_enotsup`, `spin_ut` |
| barrier | accepted when PG-4 exists; shared round state inline in the 32-byte object | `pthread_shared::shared_barrier_synchronises_three_real_threads`, `barrier_ut` |
| once | no pshared attribute; the atomic state works in shared memory | `once_ut` |
| robust mutex | accepted; kernel PG-5 robust list walks the TCB head on exit and death | `pthread_shared::sys_kernel_declares_pg4_and_pg5`, `mutex_ut` |

Cancellation/cleanup matrix: `pthread_cond_wait`, `pthread_cond_timedwait`,
`pthread_cond_clockwait`, `pthread_join`, `sem_wait`, `sem_timedwait` and `sem_clockwait` are
cancellation points and class N (never restarted); shared mutex/rwlock/spinlock/barrier/once are
not cancellation points. `PTHREAD_CANCELED` and cleanup handlers are asserted by
`cancel_ut::cancellation_runs_cleanup_and_exits_with_pthread_canceled` and
`cancel_ut::asynchronous_cancellation_acts_at_the_state_change`.

The shared recursive mutex owner identity ports FreeBSD `sys/kern/kern_umtx.c::do_lock_normal`
(BSD-2-Clause, pin `133344405f532bd54ff3629a77d4c4e062f01fdb`): `do_lock_umutex` dispatches with
`id = td->td_tid`, the system-wide live thread id, never a process-local counter.

Donor: FreeBSD `lib/libthr/thread/thr_barrier.c` (BSD-2-Clause) for the round/cycle behaviour,
`thr_cancel.c::_thr_cancel_enter2/_thr_cancel_leave` (BSD-2-Clause) for the cancellation
boundaries; `thr_mutex.c::mutex_init_robust` is BSD-4-Clause and was used for behaviour only.
