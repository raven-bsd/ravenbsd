// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Blocking transition shared with the deterministic host boundary tests.

use core::sync::atomic::Ordering;

use raven_abi::errno::Errno;

use super::{
    INITIALIZED, SwitchReason, ThreadState, current_thread, kick_pending, lock_block, lock_cpu,
    note_unblock, schedule_locked, sync, this_cpu, thread_retiring, time,
};

/// Block the current thread until a wakeup arrives.
///
/// A wakeup that raced with the caller's setup is consumed here. Returns the wake status (0 or
/// `-errno`).
#[allow(dead_code)] // Blocking primitives are consumed by the syscall/futex path (x86-64 today, S14c on aarch64).
pub fn block_current() -> isize {
    if !INITIALIZED.load(Ordering::Acquire) {
        return 0;
    }
    let _guard = sync::critical();
    let current = {
        let slot = lock_cpu(this_cpu());
        match slot.as_ref().and_then(|state| state.current.clone()) {
            Some(current) => current,
            None => return 0,
        }
    };
    let block = lock_block(&current);
    if current.pending_wake.swap(false, Ordering::SeqCst) {
        current.set_state(ThreadState::Running);
        current.interruptible.store(false, Ordering::SeqCst);
        return current.wake_status.load(Ordering::SeqCst) as isize;
    }
    if current.interruptible.load(Ordering::Acquire) && kick_pending(&current) {
        current.set_state(ThreadState::Running);
        current.interruptible.store(false, Ordering::SeqCst);
        return Errno::EINTR.to_ret();
    }
    current.set_state(ThreadState::Blocked);
    current.process.wait_object.store(
        current.block_token.load(Ordering::SeqCst),
        Ordering::Relaxed,
    );
    if current.pending_wake.swap(false, Ordering::SeqCst) {
        current.set_state(ThreadState::Running);
        note_unblock(&current);
        current.interruptible.store(false, Ordering::SeqCst);
        return current.wake_status.load(Ordering::SeqCst) as isize;
    }
    if current.interruptible.load(Ordering::Acquire) && kick_pending(&current) {
        current.set_state(ThreadState::Running);
        note_unblock(&current);
        current.interruptible.store(false, Ordering::SeqCst);
        return Errno::EINTR.to_ret();
    }
    crate::syscall::dtrace::context::park(&current);
    drop(block);
    // The blocked frame must not own an `Arc<Thread>` across the switch. A terminal-process
    // filter can reap this thread without resuming it, and every Arc local left on the abandoned
    // stack can never be dropped. The scheduler keeps the thread alive through the parked
    // self-reference and the wait-queue/sleeper entries; re-fetch it after resuming.
    drop(current);
    let block_start = time::now_ns();
    schedule_locked(SwitchReason::Voluntary);
    let Some(current) = current_thread() else {
        return 0;
    };
    // Wall time spent blocked is not CPU time: accumulate it for `dispatch` to subtract from the
    // syscall interval. `user_enter_ns` is zero while the thread is in kernel mode, so it is free
    // for this use until the syscall-return path starts the next user interval.
    let blocked = time::now_ns().saturating_sub(block_start);
    if blocked != 0 {
        current.user_enter_ns.fetch_add(blocked, Ordering::AcqRel);
    }
    // A woken thread of a terminal process or an exec-retired sibling must not return to user
    // mode and must not exit on this abandoned frame either: the syscall handler above still owns
    // its `Arc<Process>` caller, and a dead stack is freed without running destructors (S170: one
    // surviving `caller` per terminated blocked thread, `refs=2`). Return an interruption so the
    // handler unwinds to the syscall-return boundary, which drops those references and exits the
    // thread there (FreeBSD `exit1`/`thread_single(SINGLE_EXIT)` stops siblings through their
    // syscall return, never by abandoning the frame).
    if thread_retiring(&current) {
        crate::syscall::dtrace::context::resumed(&current, Errno::EINTR.to_ret());
        drop(current);
        return Errno::EINTR.to_ret();
    }
    note_unblock(&current);
    current.interruptible.store(false, Ordering::SeqCst);
    if kick_pending(&current) {
        crate::syscall::dtrace::context::resumed(&current, Errno::EINTR.to_ret());
        return Errno::EINTR.to_ret();
    }
    crate::syscall::dtrace::context::resumed(
        &current,
        current.wake_status.load(Ordering::SeqCst) as isize,
    );
    current.wake_status.load(Ordering::SeqCst) as isize
}
